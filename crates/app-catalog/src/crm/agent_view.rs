//! What an agent reads of the CRM and proposes for it (src/backend/crm/crm-agent-view.ts, `CrmAgentView`, and the
//! `agentFind`, `agentCustomer`, `agentPayments`, `agentPropose` operations of crm.ts). The agent tools `crm_find`,
//! `crm_customer`, `crm_payments` and `crm_propose` call these with their checked arguments.
//!
//! An agent needs the CRM on and its access (`crm_agent_access`). The private fields of the CRM are hidden or left out.
//! A proposal waits for a person on the CRM page.
use std::collections::HashSet;

use serde_json::{Map, Value, json};

use super::Crm;
use super::contract::{LIMIT_PENDING_PROPOSALS, LIMIT_REASON, PRIVATE_FIELDS, TEXT_FIELDS, is_crm_proposed_change};
use super::store::{
    AGENT_PENDING_PROPOSALS, CrmError, CrmResult, Payment, Store, customer_columns, decode_activity, decode_customer,
    decode_number_cursor, decode_payment, encode_cursor, missing, normalize_search, payment_select, refused,
};
use crate::js::{number_value, stringify};
use crate::sql::{self, Fail, Row, int, opt_text, required_number, text};
use crate::text::crm as texts;

const HIDDEN: &str = "hidden";
const DEFAULT_LIMIT: f64 = 20.0;
const MAX_LIMIT: f64 = 100.0;
const CUSTOMER_OPEN_PAYMENTS: i64 = 50;
const CUSTOMER_PAID_PAYMENTS: i64 = 10;
const CUSTOMER_ACTIVITY: i64 = 20;
const AGENT_NOT_ALLOWED: &str = "This agent cannot use the CRM. An owner or admin can let it in: open the CRM page, click Suggestions, click the button with the number of agents, and turn on this agent.";
const FIELD_PRIVATE: &str = "This field is private. Agents cannot read it or filter by it.";
const AMOUNT_INVALID: &str = "Write the amount as a number, such as 129.00.";
const CRM_OFF: &str = "The CRM is off. An owner or admin can turn it on in Server Settings > Experimental.";

type Hidden = HashSet<String>;

fn hidden_list(hidden: &Hidden) -> Value {
    Value::Array(PRIVATE_FIELDS.iter().filter(|field| hidden.contains(**field)).map(|field| json!(field)).collect())
}

fn activity_parts(kind: &str, field: Option<&Value>) -> Vec<&'static str> {
    let mut parts = Vec::new();
    let field = field.and_then(Value::as_str);
    if kind == "status-changed" {
        parts.push("status");
    }
    if kind == "tags-changed" {
        parts.push("tags");
    }
    if kind.starts_with("plan-") {
        parts.push("plans");
    }
    match field {
        Some("ownerAgentId") => parts.push("owner"),
        Some("method") => parts.push("method"),
        Some("amountMinor") => parts.push("amounts"),
        Some("dueOn" | "paidAt") => parts.push("dates"),
        _ => {}
    }
    parts
}

fn part_keys(part: &str) -> &'static [&'static str] {
    match part {
        "amounts" => &["amountMinor"],
        "dates" => &["dueOn", "paidAt", "startsOn", "endsOn"],
        "plans" => &["plan", "label"],
        _ => &[],
    }
}

/// The digits after the point of a currency (`Intl.NumberFormat` `maximumFractionDigits`, CLDR currency data).
fn currency_exponent(currency: &str) -> usize {
    match currency {
        "BHD" | "JOD" | "KWD" | "LYD" | "OMR" | "TND" => 3,
        "CLF" | "UYW" => 4,
        "ADP" | "AFN" | "ALL" | "BIF" | "BYR" | "CLP" | "DJF" | "ESP" | "GNF" | "IQD" | "IRR" | "ISK" | "ITL" | "JPY"
        | "KMF" | "KPW" | "KRW" | "LAK" | "LBP" | "LUF" | "MGA" | "MGF" | "MMK" | "MRO" | "PYG" | "RSD" | "RWF"
        | "SLL" | "SOS" | "STD" | "SYP" | "TMM" | "TRL" | "UGX" | "UYI" | "VND" | "VUV" | "XAF" | "XOF" | "XPF"
        | "YER" | "ZMK" | "ZWD" => 0,
        _ => 2,
    }
}

fn number_text(value: f64) -> String {
    match number_value(value) {
        Value::Number(number) => number.to_string(),
        other => other.to_string(),
    }
}

/// `formatCrmAmount(minor, currency)`.
fn format_amount(minor: f64, currency: &str) -> String {
    let exponent = currency_exponent(currency);
    let mut digits = number_text(minor);
    while digits.len() < exponent + 1 {
        digits.insert(0, '0');
    }
    let value = if exponent == 0 {
        digits
    } else {
        let split = digits.len() - exponent;
        format!("{}.{}", &digits[..split], &digits[split..])
    };
    format!("{value} {currency}")
}

/// `text.trim().replace(/^\d{1,3}(?:,\d{3})+(?=\.|\s|$)/u, (whole) => whole.replaceAll(",", ""))`.
fn without_group_commas(plain: &str) -> String {
    let bytes = plain.as_bytes();
    let head = bytes.iter().take_while(|byte| byte.is_ascii_digit()).count();
    if !(1..=3).contains(&head) {
        return plain.to_owned();
    }
    let mut ends = Vec::new();
    let mut at = head;
    while at + 4 <= bytes.len() && bytes[at] == b',' && bytes[at + 1..at + 4].iter().all(u8::is_ascii_digit) {
        at += 4;
        ends.push(at);
    }
    let fits = |end: usize| plain[end..].chars().next().is_none_or(|next| next == '.' || next.is_whitespace());
    match ends.into_iter().rev().find(|end| fits(*end)) {
        Some(end) => format!("{}{}", plain[..end].replace(',', ""), &plain[end..]),
        None => plain.to_owned(),
    }
}

/// `parseCrmAmount(text, currency)`: the amount in minor units.
fn parse_amount(amount: &str, currency: &str) -> CrmResult<f64> {
    static AMOUNT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^([0-9]+)(?:\.([0-9]+))?(?:\s+([A-Za-z]{3}))?$").unwrap_or_else(|error| panic!("{error}"))
    });
    let plain = without_group_commas(crate::js::js_trim(amount));
    let Some(found) = AMOUNT.captures(&plain) else { return refused(AMOUNT_INVALID) };
    let whole = found.get(1).map_or("", |part| part.as_str());
    if found.get(3).is_some_and(|code| code.as_str().to_uppercase() != currency) {
        return refused(AMOUNT_INVALID);
    }
    let exponent = currency_exponent(currency);
    let fraction = found.get(2).map_or("", |part| part.as_str()).trim_end_matches('0');
    if fraction.len() > exponent {
        return Err(Fail::Expected(CrmError::refused(&format!(
            "The amount has too many decimal places for {currency}."
        ))));
    }
    let digits = format!("{whole}{fraction:0<exponent$}");
    let digits = digits.trim_start_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    if digits.len() > 13 {
        return refused(AMOUNT_INVALID);
    }
    Ok(digits.parse::<f64>().unwrap_or(0.0))
}

/// `compact(record)`: no null, empty text or empty list.
fn compact(record: Vec<(&str, Value)>) -> Map<String, Value> {
    record
        .into_iter()
        .filter(|(_, value)| match value {
            Value::Null => false,
            Value::String(text) => !text.is_empty(),
            Value::Array(items) => !items.is_empty(),
            _ => true,
        })
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

/// `limitOf(limit)`.
fn limit_of(limit: Option<f64>) -> i64 {
    limit.unwrap_or(DEFAULT_LIMIT).trunc().clamp(1.0, MAX_LIMIT) as i64
}

fn field<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    value.get(key).and_then(Value::as_str)
}

/// `CrmAgentView` on one store.
struct View<'s, 'a> {
    store: &'s Store<'a>,
}

impl View<'_, '_> {
    /// `#allow(agentId)`: the hidden fields.
    fn allow(&self, agent_id: &str) -> CrmResult<Hidden> {
        let found =
            sql::get(self.store.db, "SELECT 1 AS found FROM crm_agent_access WHERE agent_id = ?", &[text(agent_id)])?;
        if found.is_none() {
            return refused(AGENT_NOT_ALLOWED);
        }
        Ok(self.store.private_fields()?.into_iter().collect())
    }

    fn name(name: &str, number: f64, hidden: &Hidden) -> String {
        if hidden.contains("name") { format!("Customer {}", number_text(number)) } else { name.to_owned() }
    }

    fn status_name(&self, status_id: &str) -> CrmResult<String> {
        let statuses = self.store.statuses()?;
        Ok(statuses
            .into_iter()
            .find(|status| status.id == status_id)
            .and_then(|status| status.label)
            .unwrap_or_else(|| status_id.to_owned()))
    }

    fn resolve_status(&self, value: &str) -> CrmResult<String> {
        let lower = value.to_lowercase();
        let found = self.store.statuses()?.into_iter().find(|status| {
            status.id == value || status.label.as_ref().is_some_and(|label| label.to_lowercase() == lower) || status.id == lower
        });
        match found {
            Some(status) => Ok(status.id),
            None => missing(texts::STATUS_MISSING),
        }
    }

    fn resolve_tag(&self, value: &str) -> CrmResult<String> {
        let lower = value.to_lowercase();
        match self.store.tags()?.into_iter().find(|(id, label)| id == value || label.to_lowercase() == lower) {
            Some((id, _)) => Ok(id),
            None => missing(texts::TAG_MISSING),
        }
    }

    fn tag_labels(&self, tag_ids: &[Value]) -> CrmResult<Vec<Value>> {
        let tags = self.store.tags()?;
        Ok(tag_ids
            .iter()
            .filter_map(|id| tags.iter().find(|(tag, _)| Some(tag.as_str()) == id.as_str()).map(|(_, label)| json!(label)))
            .collect())
    }

    /// `#summary(customer, hidden)`.
    fn summary(&self, customer: &Value, hidden: &Hidden) -> CrmResult<Map<String, Value>> {
        let amounts = !hidden.contains("amounts");
        let dates = !hidden.contains("dates");
        let currency = field(customer, "currency").unwrap_or_default();
        let number = customer["number"].as_f64().unwrap_or_default();
        let open = customer["openMinor"].as_f64().unwrap_or_default();
        let late = customer["lateMinor"].as_f64().unwrap_or_default();
        let tag_ids = customer["tagIds"].as_array().cloned().unwrap_or_default();
        Ok(compact(vec![
            ("id", customer["id"].clone()),
            ("number", customer["number"].clone()),
            ("name", json!(Self::name(field(customer, "name").unwrap_or_default(), number, hidden))),
            (
                "status",
                if hidden.contains("status") {
                    Value::Null
                } else {
                    json!(self.status_name(field(customer, "statusId").unwrap_or_default())?)
                },
            ),
            ("tags", if hidden.contains("tags") { Value::Null } else { Value::Array(self.tag_labels(&tag_ids)?) }),
            ("open", if amounts && open > 0.0 { json!(format_amount(open, currency)) } else { Value::Null }),
            ("late", if amounts && dates && late > 0.0 { json!(format_amount(late, currency)) } else { Value::Null }),
            ("nextDueOn", if dates { customer["nextDueOn"].clone() } else { Value::Null }),
        ]))
    }

    /// `#payment(payment, hidden)`.
    fn payment(payment: &Payment, hidden: &Hidden) -> Map<String, Value> {
        let opt = |value: &Option<String>| value.as_ref().map_or(Value::Null, |text| json!(text));
        compact(vec![
            ("id", json!(payment.id)),
            ("number", number_value(payment.number)),
            (
                "customer",
                json!({
                    "id": payment.customer_id,
                    "name": Self::name(&payment.customer_name, payment.customer_number, hidden),
                }),
            ),
            (
                "label",
                if hidden.contains("plans") && payment.plan_id.is_some() { Value::Null } else { json!(payment.label) },
            ),
            (
                "amount",
                if hidden.contains("amounts") {
                    Value::Null
                } else {
                    json!(format_amount(payment.amount_minor, &payment.currency))
                },
            ),
            ("dueOn", if hidden.contains("dates") { Value::Null } else { json!(payment.due_on) }),
            ("paidAt", if hidden.contains("dates") { Value::Null } else { opt(&payment.paid_at) }),
            ("planId", if hidden.contains("plans") { Value::Null } else { opt(&payment.plan_id) }),
            ("method", if hidden.contains("method") { Value::Null } else { opt(&payment.method) }),
            ("source", opt(&payment.source)),
        ])
    }

    /// `#activity(activity, hidden)`.
    fn activity(activity: &Value, hidden: &Hidden) -> Option<Map<String, Value>> {
        let kind = field(activity, "kind").unwrap_or_default();
        let mut details = activity["details"].as_object().cloned().unwrap_or_default();
        let changed = details.get("field").cloned();
        if activity_parts(kind, changed.as_ref()).iter().any(|part| hidden.contains(*part)) {
            return None;
        }
        let changed = changed.as_ref().and_then(Value::as_str);
        if let Some(name) = changed
            && TEXT_FIELDS.iter().any(|(text_field, _)| *text_field == name)
            && hidden.contains(name)
        {
            details.insert("from".into(), json!(HIDDEN));
            details.insert("to".into(), json!(HIDDEN));
        }
        for part in hidden {
            for key in part_keys(part) {
                details.remove(*key);
            }
        }
        if kind == "customer-linked" && hidden.contains("stripeCustomerId") {
            details.remove("id");
        }
        if let Some(currency) = details.get("currency").and_then(Value::as_str).map(str::to_owned) {
            let mut keys = vec!["amountMinor"];
            if changed == Some("amountMinor") {
                keys.extend(["from", "to"]);
            }
            for key in keys {
                if let Some(value) = details.get(key).and_then(Value::as_f64) {
                    let target = if key == "amountMinor" { "amount" } else { key };
                    details.insert(target.into(), json!(format_amount(value, &currency)));
                }
            }
            if changed == Some("amountMinor") {
                details.insert("field".into(), json!("amount"));
            }
            details.remove("amountMinor");
            details.remove("currency");
        }
        let actor = &activity["actor"];
        let by = if field(actor, "kind") == Some("person") {
            actor.get("name").filter(|name| !name.is_null()).cloned().unwrap_or_else(|| json!("owner"))
        } else {
            actor["id"].clone()
        };
        let mut record = vec![
            ("at", activity["createdAt"].clone()),
            ("kind", activity["kind"].clone()),
            ("by", by),
            ("proposedBy", activity["proposedBy"].clone()),
        ];
        for (key, value) in &details {
            match record.iter_mut().find(|(known, _)| *known == key.as_str()) {
                Some(slot) => slot.1 = value.clone(),
                None => record.push((key.as_str(), value.clone())),
            }
        }
        Some(compact(record))
    }

    /// `find(agentId, input)`.
    fn find(&self, agent_id: &str, input: &Value) -> CrmResult<Value> {
        static NUMBER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"(?i)^(?:customer\s*)?#?([0-9]{1,15})$").unwrap_or_else(|error| panic!("{error}"))
        });
        let hidden = self.allow(agent_id)?;
        let today = self.store.today();
        let mut values: Vec<rusqlite::types::Value> = vec![text(today)];
        let param = |value: rusqlite::types::Value, values: &mut Vec<rusqlite::types::Value>| {
            values.push(value);
            format!("?{}", values.len())
        };
        let mut conditions: Vec<String> = Vec::new();
        let query = field(input, "query").map(crate::js::js_trim).filter(|query| !query.is_empty());
        if let Some(query) = query {
            let mut matches: Vec<String> = Vec::new();
            let visible: Vec<&str> =
                TEXT_FIELDS.iter().map(|(name, _)| *name).filter(|name| !hidden.contains(*name)).collect();
            if !visible.is_empty() {
                let mut pattern = String::from("%");
                for c in normalize_search(query).chars() {
                    if matches!(c, '\\' | '%' | '_') {
                        pattern.push('\\');
                    }
                    pattern.push(c);
                }
                pattern.push('%');
                let fields = param(text(stringify(&json!(visible))), &mut values);
                let pattern = param(text(pattern), &mut values);
                matches.push(format!(
                    "EXISTS (SELECT 1 FROM json_each(c.search_text) AS j
          WHERE j.key IN (SELECT value FROM json_each({fields}))
          AND j.value LIKE {pattern} ESCAPE '\\')"
                ));
            }
            if let Some(number) = NUMBER.captures(query).and_then(|found| found.get(1)) {
                let number = number.as_str().parse::<i64>().unwrap_or_default();
                matches.push(format!("c.number = {}", param(int(number), &mut values)));
            }
            conditions.push(if matches.is_empty() { "0".to_owned() } else { format!("({})", matches.join(" OR ")) });
        }
        let refuse_private = |part: &str| if hidden.contains(part) { refused(FIELD_PRIVATE) } else { Ok(()) };
        let status = field(input, "status");
        let tag = field(input, "tag");
        let payment = field(input, "payment");
        if status.is_some() {
            refuse_private("status")?;
        }
        if tag.is_some() {
            refuse_private("tags")?;
        }
        if matches!(payment, Some("late" | "paid-up")) {
            refuse_private("dates")?;
        }
        if let Some(status) = status {
            let status_id = self.resolve_status(status)?;
            conditions.push(format!("c.status_id = {}", param(text(status_id), &mut values)));
        }
        if let Some(tag) = tag {
            let tag_id = self.resolve_tag(tag)?;
            conditions.push(format!(
                "EXISTS (SELECT 1 FROM crm_customer_tags AS ct WHERE ct.customer_id = c.customer_id AND ct.tag_id = {})",
                param(text(tag_id), &mut values)
            ));
        }
        let late = "EXISTS (SELECT 1 FROM crm_payments AS p WHERE p.customer_id = c.customer_id AND p.paid_at IS NULL AND p.due_on < ?1)";
        match payment {
            Some("late") => conditions.push(late.to_owned()),
            Some("paid-up") => conditions.push(format!("NOT {late}")),
            Some("open") => conditions.push(
                "EXISTS (SELECT 1 FROM crm_payments AS p WHERE p.customer_id = c.customer_id AND p.paid_at IS NULL)".to_owned(),
            ),
            _ => {}
        }
        if let Some(cursor) = field(input, "cursor") {
            // `Number(cursor)` must be a safe integer of 0 or more.
            let after = crate::js::js_trim(cursor);
            let parsed = if after.is_empty() { Some(0.0) } else { after.parse::<f64>().ok() };
            let Some(after) = parsed.filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n <= crate::js::MAX_SAFE_INTEGER) else {
                return refused(texts::BAD_CURSOR);
            };
            conditions.push(format!("c.number > {}", param(int(after as i64), &mut values)));
        }
        let limit = limit_of(input.get("limit").and_then(Value::as_f64));
        let filter = if conditions.is_empty() { String::new() } else { format!("WHERE {}", conditions.join(" AND ")) };
        let statement = format!(
            "SELECT {} FROM crm_customers AS c
           {filter} ORDER BY c.number LIMIT {}",
            customer_columns(),
            param(int(limit + 1), &mut values)
        );
        let rows = sql::all(self.store.db, &statement, &values)?;
        let customers = rows.iter().take(limit as usize).map(decode_customer).collect::<CrmResult<Vec<Value>>>()?;
        let mut out = Map::new();
        let mut listed = Vec::new();
        for customer in &customers {
            listed.push(Value::Object(self.summary(customer, &hidden)?));
        }
        out.insert("customers".into(), Value::Array(listed));
        if rows.len() as i64 > limit
            && let Some(last) = customers.last()
        {
            out.insert("next".into(), json!(number_text(last["number"].as_f64().unwrap_or_default())));
        }
        out.extend(compact(vec![("hiddenFields", hidden_list(&hidden))]));
        Ok(Value::Object(out))
    }

    fn customer_payments(&self, customer_id: &str, condition: &str, order: &str, limit: i64, hidden: &Hidden) -> CrmResult<Vec<Value>> {
        let statement = format!("{} WHERE p.customer_id = ? AND {condition} ORDER BY {order} LIMIT ?", payment_select());
        let rows = sql::all(self.store.db, &statement, &[text(customer_id), int(limit)])?;
        rows.iter()
            .map(|row| {
                let mut payment = Self::payment(&decode_payment(row)?, hidden);
                payment.remove("customer");
                Ok(Value::Object(payment))
            })
            .collect()
    }

    /// `customer(agentId, customerId)`.
    fn customer(&self, agent_id: &str, customer_id: &str) -> CrmResult<Value> {
        let hidden = self.allow(agent_id)?;
        let customer = self.store.customer(customer_id)?;
        let id = field(&customer, "id").unwrap_or_default().to_owned();
        let texts: Vec<(&str, Value)> = TEXT_FIELDS
            .iter()
            .filter(|(name, _)| *name != "name")
            .map(|(name, _)| (*name, if hidden.contains(*name) { json!(HIDDEN) } else { customer[*name].clone() }))
            .collect();
        let activity_rows = sql::all(
            self.store.db,
            "SELECT * FROM crm_activity WHERE customer_id = ? ORDER BY created_at DESC, activity_id DESC LIMIT ?",
            &[text(id.as_str()), int(CUSTOMER_ACTIVITY)],
        )?;
        let mut activity = Vec::new();
        for row in &activity_rows {
            if let Some(item) = Self::activity(&decode_activity(row)?, &hidden) {
                activity.push(Value::Object(item));
            }
        }
        let amounts = !hidden.contains("amounts");
        let dates = !hidden.contains("dates");
        let currency = field(&customer, "currency").unwrap_or_default().to_owned();
        let paid = customer["paidMinor"].as_f64().unwrap_or_default();
        let plans = if hidden.contains("plans") {
            Value::Null
        } else {
            Value::Array(
                customer["plans"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|plan| {
                        let amount = plan["amountMinor"].as_f64().unwrap_or_default();
                        Value::Object(compact(vec![
                            ("id", plan["id"].clone()),
                            ("name", plan["name"].clone()),
                            ("amount", if amounts { json!(format_amount(amount, &currency)) } else { Value::Null }),
                            ("every", plan["every"].clone()),
                            ("startsOn", if dates { plan["startsOn"].clone() } else { Value::Null }),
                            ("endsOn", if dates { plan["endsOn"].clone() } else { Value::Null }),
                            ("source", plan["source"].clone()),
                        ]))
                    })
                    .collect(),
            )
        };
        let (open_order, paid_order) =
            if dates { ("p.due_on, p.number", "p.paid_at DESC, p.number DESC") } else { ("p.number", "p.number DESC") };
        let open_payments = self.customer_payments(&id, "p.paid_at IS NULL", open_order, CUSTOMER_OPEN_PAYMENTS, &hidden)?;
        let recent_paid = self.customer_payments(&id, "p.paid_at IS NOT NULL", paid_order, CUSTOMER_PAID_PAYMENTS, &hidden)?;
        let mut record: Vec<(&str, Value)> = Vec::new();
        let summary = self.summary(&customer, &hidden)?;
        let texts = compact(texts);
        let mut merged = Map::new();
        merged.extend(summary);
        merged.extend(texts);
        for (key, value) in &merged {
            record.push((key.as_str(), value.clone()));
        }
        let rest = vec![
            ("owner", if hidden.contains("owner") { Value::Null } else { customer["ownerAgentId"].clone() }),
            ("method", if hidden.contains("method") { Value::Null } else { customer["method"].clone() }),
            ("currency", json!(currency)),
            ("paid", if amounts && paid > 0.0 { json!(format_amount(paid, &currency)) } else { Value::Null }),
            ("lastPaidAt", if dates { customer["lastPaidAt"].clone() } else { Value::Null }),
            ("plans", plans),
            ("openPayments", Value::Array(open_payments)),
            ("recentPaid", Value::Array(recent_paid)),
            ("activity", Value::Array(activity)),
            ("hiddenFields", hidden_list(&hidden)),
        ];
        for (key, value) in rest {
            match record.iter_mut().find(|(known, _)| *known == key) {
                Some(slot) => slot.1 = value,
                None => record.push((key, value)),
            }
        }
        Ok(Value::Object(compact(record)))
    }

    /// `payments(agentId, input)`.
    fn payments(&self, agent_id: &str, input: &Value) -> CrmResult<Value> {
        let hidden = self.allow(agent_id)?;
        let dates = !hidden.contains("dates");
        let mut conditions = vec!["p.paid_at IS NULL".to_owned()];
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        if field(input, "state") == Some("late") {
            if !dates {
                return refused(FIELD_PRIVATE);
            }
            conditions.push("p.due_on < ?".into());
            values.push(text(self.store.today()));
        }
        if let Some(customer_id) = field(input, "customerId") {
            self.store.customer_record(customer_id)?;
            conditions.push("p.customer_id = ?".into());
            values.push(text(customer_id));
        }
        if let Some(cursor) = field(input, "cursor") {
            let (due_on, number) = decode_number_cursor(cursor)?;
            if dates {
                conditions.push("(p.due_on, p.number) > (?, ?)".into());
                values.push(text(due_on));
                values.push(int(number));
            } else {
                conditions.push("p.number > ?".into());
                values.push(int(number));
            }
        }
        let limit = limit_of(input.get("limit").and_then(Value::as_f64));
        let order = if dates { "p.due_on, p.number" } else { "p.number" };
        values.push(int(limit + 1));
        let statement = format!("{} WHERE {} ORDER BY {order} LIMIT ?", payment_select(), conditions.join(" AND "));
        let rows = sql::all(self.store.db, &statement, &values)?;
        let payments = rows.iter().map(decode_payment).collect::<CrmResult<Vec<Payment>>>()?;
        let shown: Vec<&Payment> = payments.iter().take(limit as usize).collect();
        let mut out = Map::new();
        out.insert("payments".into(), shown.iter().map(|payment| Value::Object(Self::payment(payment, &hidden))).collect());
        if payments.len() as i64 > limit
            && let Some(last) = shown.last()
        {
            let key = if dates { last.due_on.as_str() } else { "" };
            out.insert("next".into(), json!(encode_cursor(key, number_value(last.number))));
        }
        out.extend(compact(vec![("hiddenFields", hidden_list(&hidden))]));
        Ok(Value::Object(out))
    }

    /// `#customerFields(fields)`.
    fn customer_fields(&self, fields: &Value) -> CrmResult<Map<String, Value>> {
        let mut out = Map::new();
        for (name, _) in TEXT_FIELDS {
            if let Some(value) = fields.get(name) {
                out.insert(name.to_owned(), value.clone());
            }
        }
        if let Some(status) = field(fields, "status") {
            out.insert("statusId".into(), json!(self.resolve_status(status)?));
        }
        if let Some(owner) = fields.get("ownerAgentId") {
            out.insert("ownerAgentId".into(), owner.clone());
        }
        if let Some(method) = fields.get("method") {
            out.insert("method".into(), method.clone());
        }
        if let Some(currency) = field(fields, "currency") {
            out.insert("currency".into(), json!(currency.to_uppercase()));
        }
        Ok(out)
    }

    /// `#proposedChange(change)`: the change of the proposal and its customer.
    fn proposed_change(&self, change: &Value) -> CrmResult<(Value, Option<String>)> {
        let store = self.store;
        let kind = field(change, "kind").unwrap_or_default();
        let without_amount = |value: &Value| -> Map<String, Value> {
            value.as_object().into_iter().flatten().filter(|(key, _)| *key != "amount").map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        Ok(match kind {
            "customer-create" => {
                let fields = &change["customer"];
                let mut customer = self.customer_fields(fields)?;
                customer.insert("name".into(), fields["name"].clone());
                customer.insert("currency".into(), json!(field(fields, "currency").unwrap_or_default().to_uppercase()));
                if let Some(tags) = fields.get("tags").and_then(Value::as_array) {
                    let ids = tags.iter().map(|tag| self.resolve_tag(tag.as_str().unwrap_or_default())).collect::<CrmResult<Vec<String>>>()?;
                    customer.insert("tagIds".into(), json!(ids));
                }
                (json!({ "kind": kind, "customer": customer }), None)
            }
            "customer-update" => {
                let customer_id = field(change, "customerId").unwrap_or_default();
                store.customer_record(customer_id)?;
                let patch = self.customer_fields(&change["patch"])?;
                (json!({ "kind": kind, "customerId": customer_id, "patch": patch }), Some(customer_id.to_owned()))
            }
            "customer-tags" => {
                let customer_id = field(change, "customerId").unwrap_or_default();
                store.customer_record(customer_id)?;
                let mut ids: Vec<String> = Vec::new();
                for tag in change["tags"].as_array().into_iter().flatten() {
                    let id = self.resolve_tag(tag.as_str().unwrap_or_default())?;
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
                (json!({ "kind": kind, "customerId": customer_id, "tagIds": ids }), Some(customer_id.to_owned()))
            }
            "plan-create" => {
                let plan = &change["plan"];
                let customer = store.customer_record(field(plan, "customerId").unwrap_or_default())?;
                let mut next = without_amount(plan);
                next.insert("amountMinor".into(), number_value(parse_amount(field(plan, "amount").unwrap_or_default(), &customer.currency)?));
                (json!({ "kind": kind, "plan": next }), Some(customer.id))
            }
            "plan-update" => {
                let plan = store.plan(field(change, "planId").unwrap_or_default())?;
                let customer = store.customer_record(&plan.customer_id)?;
                let mut patch = without_amount(&change["patch"]);
                if let Some(amount) = field(&change["patch"], "amount") {
                    patch.insert("amountMinor".into(), number_value(parse_amount(amount, &customer.currency)?));
                }
                (json!({ "kind": kind, "planId": plan.id, "patch": patch }), Some(customer.id))
            }
            "plan-end" => {
                let plan = store.plan(field(change, "planId").unwrap_or_default())?;
                (change.clone(), Some(plan.customer_id))
            }
            "payment-create" => {
                let payment = &change["payment"];
                let customer = store.customer_record(field(payment, "customerId").unwrap_or_default())?;
                let mut next = without_amount(payment);
                next.insert(
                    "amountMinor".into(),
                    number_value(parse_amount(field(payment, "amount").unwrap_or_default(), &customer.currency)?),
                );
                (json!({ "kind": kind, "payment": next }), Some(customer.id))
            }
            "payment-update" => {
                let payment = store.payment(field(change, "paymentId").unwrap_or_default())?;
                let mut patch = without_amount(&change["patch"]);
                if let Some(amount) = field(&change["patch"], "amount") {
                    patch.insert("amountMinor".into(), number_value(parse_amount(amount, &payment.currency)?));
                }
                (json!({ "kind": kind, "paymentId": payment.id, "patch": patch }), Some(payment.customer_id))
            }
            "payment-paid" => {
                let mut payment_ids: Vec<String> = Vec::new();
                for id in change["paymentIds"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    if !payment_ids.iter().any(|known| known == id) {
                        payment_ids.push(id.to_owned());
                    }
                }
                let mut customers: Vec<String> = Vec::new();
                for id in &payment_ids {
                    let customer_id = store.payment(id)?.customer_id;
                    if !customers.contains(&customer_id) {
                        customers.push(customer_id);
                    }
                }
                let customer_id = if customers.len() == 1 { customers.pop() } else { None };
                (json!({ "kind": kind, "paymentIds": payment_ids, "paidAt": change["paidAt"] }), customer_id)
            }
            "payment-split" => {
                let payment = store.payment(field(change, "paymentId").unwrap_or_default())?;
                let mut parts = Vec::new();
                for part in change["parts"].as_array().into_iter().flatten() {
                    let amount = parse_amount(field(part, "amount").unwrap_or_default(), &payment.currency)?;
                    parts.push(json!({ "amountMinor": number_value(amount), "dueOn": part["dueOn"] }));
                }
                (json!({ "kind": kind, "paymentId": payment.id, "parts": parts }), Some(payment.customer_id))
            }
            _ => return refused(texts::INVALID_CHANGE),
        })
    }

    /// `propose(agentId, input)`: the id of the new proposal.
    fn propose(&self, agent_id: &str, change: &Value, reason: &str, thread_id: Option<&str>) -> CrmResult<String> {
        self.allow(agent_id)?;
        let (change, customer_id) = self.proposed_change(change)?;
        if !is_crm_proposed_change(&change) || reason.encode_utf16().count() > LIMIT_REASON {
            return refused(texts::INVALID_CHANGE);
        }
        if self.store.source_owns(&change)? {
            return refused(texts::SOURCE_OWNED);
        }
        let thread_id = thread_id.filter(|thread| thread.encode_utf16().count() <= 128);
        let store = self.store;
        store.transaction(|| {
            let count = |condition: &str, values: &[rusqlite::types::Value]| -> CrmResult<f64> {
                let statement = format!("SELECT count(*) AS count FROM crm_proposals WHERE state = 'pending' {condition}");
                let row: Row = sql::get(store.db, &statement, values)?.unwrap_or_default();
                required_number(&row, "count")
            };
            if count("AND agent_id = ?", &[text(agent_id)])? >= AGENT_PENDING_PROPOSALS as f64
                || count("", &[])? >= LIMIT_PENDING_PROPOSALS as f64
            {
                return refused(texts::TOO_MANY_PROPOSALS);
            }
            let proposal_id = store.new_id();
            sql::run(
                store.db,
                "INSERT INTO crm_proposals (proposal_id, agent_id, customer_id, thread_id, reason, change_json, created_at)
           VALUES (?, ?, ?, ?, ?, ?, ?)",
                &[
                    text(proposal_id.as_str()),
                    text(agent_id),
                    opt_text(customer_id.clone()),
                    opt_text(thread_id),
                    text(reason),
                    text(stringify(&change)),
                    text(store.timestamp()),
                ],
            )?;
            Ok(proposal_id)
        })
    }
}

impl Crm {
    /// `agentAttempt(work)`: the work on the CRM tables while the CRM is on.
    fn agent_attempt<T>(&self, work: impl FnOnce(&View<'_, '_>) -> CrmResult<T>) -> CrmResult<T> {
        if !self.settings.enabled().map_err(Fail::Defect)? {
            return refused(CRM_OFF);
        }
        self.with_store(|store| work(&View { store }))
    }

    /// `agentFind(agentId, input)`: `{ query?, status?, tag?, payment?, cursor?, limit? }`.
    pub fn agent_find(&self, agent_id: &str, input: &Value) -> CrmResult<Value> {
        self.agent_attempt(|view| view.find(agent_id, input))
    }

    /// `agentCustomer(agentId, customerId)`.
    pub fn agent_customer(&self, agent_id: &str, customer_id: &str) -> CrmResult<Value> {
        self.agent_attempt(|view| view.customer(agent_id, customer_id))
    }

    /// `agentPayments(agentId, input)`: `{ state, customerId?, cursor?, limit? }`.
    pub fn agent_payments(&self, agent_id: &str, input: &Value) -> CrmResult<Value> {
        self.agent_attempt(|view| view.payments(agent_id, input))
    }

    /// `agentPropose(agentId, { change, reason, threadId })`: the proposal id; the CRM views load again.
    pub fn agent_propose(&self, agent_id: &str, change: &Value, reason: &str, thread_id: Option<&str>) -> CrmResult<String> {
        let proposal_id = self.agent_attempt(|view| view.propose(agent_id, change, reason, thread_id))?;
        self.changed();
        Ok(proposal_id)
    }
}
