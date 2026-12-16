//! CRM stores (`crm/crm-store.ts`, `crm/crm-source-store.ts`, `crm/crm-agent-view.ts`; tables `crm_*`), behind
//! `CODEBOT_RUST_DB_CRM`.
//!
//! Split (same as the messaging stores): TypeScript decodes rows, owns ids, the clock (`today` is an argument) and the
//! CRM rules; Rust runs the SQL. Single statements are a named catalogue (`db:crm.q`, input `{op, args}`; `args` are
//! the positional parameters the TypeScript code binds). The statements TypeScript builds from parts are catalogue
//! entries whose name carries the parts (`paymentsPage:open:c:a`, see [`statement`]); the customer search of the agent
//! view is one endpoint (`find`, input [`FindInput`]).
//!
//! What is here: every read, and the writes that run outside a TS save step (`sourceState`). The writes inside
//! `CrmStore.transaction` (`apply`, `propose`, the proposal decision, the source store's `insert`, `delete`, `apply`)
//! stay on the TypeScript connection: they read what they wrote in the same transaction, so they need the CRM rules in
//! Rust. A Rust port of those rules exists (`codebot_app_catalog::crm`, owner CATALOG); moving it here is an open
//! decision (`p4-db.md`, "CRM").
//!
//! A Rust caller can use the same text: [`customer_columns`], [`payment_select`], [`statement`], [`find_sql`].

use crate::area_sql::{Mode, query, run_catalogue, sql_arg};
use crate::schema::{DbError, Result};
use crate::store::CodeBotDb;
use rusqlite::types::Value as Sql;
use serde::Deserialize;
use serde_json::Value;

pub const METHODS: &[&str] = &["q", "find"];

/// `crmSourceKindColumn(alias)`.
pub fn source_kind_column(alias: &str) -> String {
    format!("(SELECT s.kind FROM crm_sources AS s WHERE s.source_id = {alias}.source_id)")
}

/// `CRM_CUSTOMER_COLUMNS` (`?1` is today's local date).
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

/// `CRM_PAYMENT_SELECT`.
pub fn payment_select() -> String {
    format!(
        "SELECT p.*, c.currency, c.number AS customer_number, c.name AS customer_name,
  {} AS source_kind FROM crm_payments AS p JOIN crm_customers AS c ON c.customer_id = p.customer_id",
        source_kind_column("p")
    )
}

/// The parts of a name like `paymentsPage:open:c:a`, each checked against its allowed values.
fn parts<'a, const N: usize>(op: &'a str, name: &str, allowed: [&[&str]; N]) -> Option<[&'a str; N]> {
    let rest = op.strip_prefix(name)?.strip_prefix(':')?;
    let found: Vec<&str> = rest.split(':').collect();
    if found.len() != N || found.iter().zip(allowed).any(|(part, values)| !values.contains(part)) {
        return None;
    }
    found.try_into().ok()
}

/// The statement catalogue: `(mode, sql)` of `op`.
///
/// Names with parts (each part is one of the listed values, `-` means absent):
/// - `paymentsPage:<open|paid>:<c|->:<a|->`: `CrmStore.payments` (customer filter, cursor); args: the customer id, the
///   cursor key and number, the limit.
/// - `activityPage:<a|->`: `CrmStore.activity`; args: customer id, the cursor time and id, the limit.
/// - `sourceState:<s|->:<k|->`: `CrmSourceStore.setState` (with `synced_at`, with `skipped_json`).
/// - `customerPayments:<open|paid>:<dates|plain>`: the payments of `CrmAgentView.customer`.
/// - `agentPayments:<l|->:<c|->:<d|n|->:<dates|plain>`: `CrmAgentView.payments` (late, customer, cursor by date or by
///   number, order by date).
pub fn statement(op: &str) -> Option<(Mode, String)> {
    let get = |sql: String| Some((Mode::Get, sql));
    let all = |sql: String| Some((Mode::All, sql));
    let run = |sql: String| Some((Mode::Run, sql));
    let fixed = match op {
        // crm-store.ts
        "customerRecord" => get("SELECT * FROM crm_customers WHERE customer_id = ?".into()),
        "customer" => get(format!("SELECT {} FROM crm_customers AS c WHERE c.customer_id = ?2", customer_columns())),
        "plan" => get(format!(
            "SELECT p.*, {} AS source_kind FROM crm_plans AS p WHERE p.plan_id = ?",
            source_kind_column("p")
        )),
        "payment" => get(format!("{} WHERE p.payment_id = ?", payment_select())),
        "status" => get("SELECT * FROM crm_statuses WHERE status_id = ?".into()),
        "tag" => get("SELECT * FROM crm_tags WHERE tag_id = ?".into()),
        "statuses" => all("SELECT * FROM crm_statuses ORDER BY position, status_id".into()),
        "tags" => all("SELECT * FROM crm_tags ORDER BY label, tag_id".into()),
        "privateFields" => all("SELECT field FROM crm_private_fields".into()),
        "sources" => all("SELECT * FROM crm_sources ORDER BY kind".into()),
        "source" => get("SELECT * FROM crm_sources WHERE source_id = ?".into()),
        "hasAgentAccess" => get("SELECT 1 AS found FROM crm_agent_access WHERE agent_id = ?".into()),
        "tagIdsOf" => all("SELECT tag_id FROM crm_customer_tags WHERE customer_id = ?".into()),
        // TS writes the limit (`CRM_LIMITS.pendingProposals`) into the text; here it is the one argument.
        "pendingProposals" => all(
            "SELECT * FROM crm_proposals WHERE state = 'pending'
           ORDER BY created_at DESC, proposal_id DESC LIMIT ?"
                .into(),
        ),
        "agentIds" => all("SELECT agent_id FROM crm_agent_access ORDER BY granted_at, agent_id".into()),
        "customersPage" => all(format!(
            "SELECT {} FROM crm_customers AS c WHERE c.number > ?2 ORDER BY c.number LIMIT ?3",
            customer_columns()
        )),
        // crm-source-store.ts
        "openRefs" => all(
            "SELECT source_ref FROM crm_plans WHERE source_id = ?1 AND (ends_on IS NULL OR ends_on >= ?2)
           UNION ALL SELECT source_ref FROM crm_payments WHERE source_id = ?1 AND paid_at IS NULL"
                .into(),
        ),
        // crm-agent-view.ts
        "customerActivity" => all(
            "SELECT * FROM crm_activity WHERE customer_id = ? ORDER BY created_at DESC, activity_id DESC LIMIT ?".into(),
        ),
        _ => None,
    };
    if fixed.is_some() {
        return fixed;
    }
    if let Some([state, customer, after]) = parts(op, "paymentsPage", [&["open", "paid"], &["c", "-"], &["a", "-"]]) {
        let open = state == "open";
        let mut clauses = vec![if open { "p.paid_at IS NULL" } else { "p.paid_at IS NOT NULL" }];
        if customer == "c" {
            clauses.push("p.customer_id = ?");
        }
        if after == "a" {
            clauses.push(if open { "(p.due_on, p.number) > (?, ?)" } else { "(p.paid_at, p.number) < (?, ?)" });
        }
        let order = if open { "p.due_on, p.number" } else { "p.paid_at DESC, p.number DESC" };
        return all(format!("{} WHERE {} ORDER BY {order} LIMIT ?", payment_select(), clauses.join(" AND ")));
    }
    if let Some([after]) = parts(op, "activityPage", [&["a", "-"]]) {
        let after = if after == "a" { "AND (created_at, activity_id) < (?, ?)" } else { "" };
        return all(format!(
            "SELECT * FROM crm_activity WHERE customer_id = ? {after}
           ORDER BY created_at DESC, activity_id DESC LIMIT ?"
        ));
    }
    if let Some([synced, skipped]) = parts(op, "sourceState", [&["s", "-"], &["k", "-"]]) {
        let mut sets = vec!["state = ?", "error_code = ?"];
        if synced == "s" {
            sets.push("synced_at = ?");
        }
        if skipped == "k" {
            sets.push("skipped_json = ?");
        }
        return run(format!("UPDATE crm_sources SET {} WHERE source_id = ?", sets.join(", ")));
    }
    if let Some([state, dates]) = parts(op, "customerPayments", [&["open", "paid"], &["dates", "plain"]]) {
        let (clause, order) = match (state, dates) {
            ("open", "dates") => ("p.paid_at IS NULL", "p.due_on, p.number"),
            ("open", _) => ("p.paid_at IS NULL", "p.number"),
            (_, "dates") => ("p.paid_at IS NOT NULL", "p.paid_at DESC, p.number DESC"),
            _ => ("p.paid_at IS NOT NULL", "p.number DESC"),
        };
        return all(format!("{} WHERE p.customer_id = ? AND {clause} ORDER BY {order} LIMIT ?", payment_select()));
    }
    if let Some([late, customer, cursor, dates]) =
        parts(op, "agentPayments", [&["l", "-"], &["c", "-"], &["d", "n", "-"], &["dates", "plain"]])
    {
        let mut clauses = vec!["p.paid_at IS NULL"];
        if late == "l" {
            clauses.push("p.due_on < ?");
        }
        if customer == "c" {
            clauses.push("p.customer_id = ?");
        }
        match cursor {
            "d" => clauses.push("(p.due_on, p.number) > (?, ?)"),
            "n" => clauses.push("p.number > ?"),
            _ => {}
        }
        let order = if dates == "dates" { "p.due_on, p.number" } else { "p.number" };
        return all(format!("{} WHERE {} ORDER BY {order} LIMIT ?", payment_select(), clauses.join(" AND ")));
    }
    None
}

/// The input of `db:crm.find` (`CrmAgentView.find`): the parts TypeScript resolved (statuses and tags by id, the search
/// pattern escaped, the private fields left out of `fields`).
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FindInput {
    /// `CrmStore.today()`.
    pub today: String,
    /// A search text was given (with no match part the search finds nothing).
    pub query: bool,
    /// The visible text fields as a JSON array text, and the `LIKE` pattern; absent when every text field is private.
    pub text: Option<FindText>,
    /// A customer number in the search text.
    pub number: Option<i64>,
    pub status_id: Option<String>,
    pub tag_id: Option<String>,
    /// `late`, `paid-up` or `open`.
    pub payment: Option<String>,
    /// Customers after this number.
    pub after: Option<i64>,
    pub limit: i64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct FindText {
    pub fields: String,
    pub pattern: String,
}

/// The statement and arguments of `CrmAgentView.find` (the same text as TS builds; `?1` is today).
pub fn find_sql(input: &FindInput) -> Result<(String, Vec<Value>)> {
    let mut values = vec![Value::from(input.today.clone())];
    let mut param = |value: Value| {
        values.push(value);
        format!("?{}", values.len())
    };
    let mut clauses: Vec<String> = Vec::new();
    if input.query {
        let mut matches = Vec::new();
        if let Some(text) = &input.text {
            let fields = param(Value::from(text.fields.clone()));
            let pattern = param(Value::from(text.pattern.clone()));
            matches.push(format!(
                "EXISTS (SELECT 1 FROM json_each(c.search_text) AS j
          WHERE j.key IN (SELECT value FROM json_each({fields}))
          AND j.value LIKE {pattern} ESCAPE '\\')"
            ));
        }
        if let Some(number) = input.number {
            matches.push(format!("c.number = {}", param(Value::from(number))));
        }
        clauses.push(if matches.is_empty() { "0".into() } else { format!("({})", matches.join(" OR ")) });
    }
    if let Some(status) = &input.status_id {
        clauses.push(format!("c.status_id = {}", param(Value::from(status.clone()))));
    }
    if let Some(tag) = &input.tag_id {
        clauses.push(format!(
            "EXISTS (SELECT 1 FROM crm_customer_tags AS ct WHERE ct.customer_id = c.customer_id AND ct.tag_id = {})",
            param(Value::from(tag.clone()))
        ));
    }
    let late = "EXISTS (SELECT 1 FROM crm_payments AS p WHERE p.customer_id = c.customer_id AND p.paid_at IS NULL AND p.due_on < ?1)";
    match input.payment.as_deref() {
        None => {}
        Some("late") => clauses.push(late.into()),
        Some("paid-up") => clauses.push(format!("NOT {late}")),
        Some("open") => clauses.push(
            "EXISTS (SELECT 1 FROM crm_payments AS p WHERE p.customer_id = c.customer_id AND p.paid_at IS NULL)".into(),
        ),
        Some(other) => return Err(DbError::Message(format!("Unknown payment filter {other}"))),
    }
    if let Some(after) = input.after {
        clauses.push(format!("c.number > {}", param(Value::from(after))));
    }
    let limit = param(Value::from(input.limit + 1));
    let filter = if clauses.is_empty() { String::new() } else { format!("WHERE {}", clauses.join(" AND ")) };
    let sql = format!(
        "SELECT {} FROM crm_customers AS c
           {filter} ORDER BY c.number LIMIT {limit}",
        customer_columns()
    );
    Ok((sql, values))
}

fn find(db: &CodeBotDb, input: &Value) -> Result<Value> {
    let input = FindInput::deserialize(input).map_err(|e| DbError::Message(e.to_string()))?;
    let (sql, values) = find_sql(&input)?;
    let args: Vec<Sql> = values.iter().map(sql_arg).collect();
    Ok(Value::Array(query(db.connection(), &sql, args)?))
}

pub fn call(db: &CodeBotDb, op: &str, input: &Value) -> Result<Value> {
    match op {
        "q" => run_catalogue(db.connection(), statement, input),
        "find" => find(db, input),
        other => Err(DbError::Message(format!("Unknown method db:crm.{other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::{FindInput, FindText, find_sql, statement};
    use crate::area_sql::Mode;

    #[test]
    fn names_with_parts_accept_only_the_listed_values() {
        assert!(statement("paymentsPage:open:c:a").is_some());
        assert!(statement("paymentsPage:open:c").is_none());
        assert!(statement("paymentsPage:open:x:a").is_none());
        assert!(statement("paymentsPage:open:c:a:-").is_none());
        assert!(statement("agentPayments:l:-:d:dates").is_some());
        assert!(statement("agentPayments:l:-:x:dates").is_none());
        assert_eq!(statement("sourceState:s:k").map(|(mode, _)| mode), Some(Mode::Run));
        assert!(statement("unknown").is_none());
    }

    #[test]
    fn find_numbers_its_parameters_like_typescript() {
        let input = FindInput {
            today: "2026-12-10".into(),
            query: true,
            text: Some(FindText { fields: "[\"name\"]".into(), pattern: "%ada%".into() }),
            number: Some(7),
            status_id: Some("lead".into()),
            tag_id: Some("t1".into()),
            payment: Some("paid-up".into()),
            after: Some(3),
            limit: 20,
        };
        let (sql, values) = find_sql(&input).expect("sql");
        assert!(sql.contains("json_each(?2)") && sql.contains("LIKE ?3") && sql.contains("c.number = ?4"));
        assert!(sql.contains("c.status_id = ?5") && sql.contains("ct.tag_id = ?6") && sql.contains("NOT EXISTS"));
        assert!(sql.contains("c.number > ?7") && sql.ends_with("LIMIT ?8"));
        assert_eq!(values.len(), 8);
        assert_eq!(values[7], 21);
        let none = find_sql(&FindInput { today: "d".into(), query: true, limit: 1, ..FindInput::default() }).expect("sql");
        assert!(none.0.contains("WHERE 0 ORDER BY"));
    }
}
