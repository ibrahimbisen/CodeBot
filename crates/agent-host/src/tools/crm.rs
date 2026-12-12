//! The CRM tools of the `codebot` namespace (`handleCrmTool` of src/backend/agent/crm-tool.ts): `crm_find`,
//! `crm_customer`, `crm_payments` and `crm_propose`.
//!
//! The gates are in [`super::codebot`]. This module checks the arguments (the zod schemas of the TS) and gives the work
//! to the app's CRM: the core sets [`CrmTools`] ([`set_crm_tools`]). A CRM refusal goes to the model with its secrets
//! masked (`redactMcp`).
use super::env::{Res, ToolEnv};
use super::errors;
use super::host_env::HostEnv;
use super::schema::{Z, int_range, one_of, text, text_max, trimmed};
use crate::host::AgentHost;
use crate::providers::BoxFuture;
use codebot_runtime::tools::zod::{Code, Issue, Pattern, S, Seg};
use codebot_runtime::tools::{ToolError, tool_failure, tool_result};
use serde_json::{Value, json};
use std::sync::{Arc, PoisonError};

/// A failed CRM call.
#[derive(Debug, Clone, PartialEq)]
pub enum CrmFailure {
    /// `CrmError`: the model reads the text.
    Refused(String),
    /// Any other failure.
    Failed(String),
}

/// The app's CRM as the tools use it.
pub trait CrmTools: Send + Sync {
    fn find(&self, agent_id: &str, input: Value) -> BoxFuture<Result<Value, CrmFailure>>;
    fn customer(&self, agent_id: &str, customer_id: &str) -> BoxFuture<Result<Value, CrmFailure>>;
    fn payments(&self, agent_id: &str, input: Value) -> BoxFuture<Result<Value, CrmFailure>>;
    /// The id of the new proposal.
    fn propose(&self, agent_id: &str, change: Value, reason: String, thread_id: Option<String>) -> BoxFuture<Result<String, CrmFailure>>;
}

/// Sets (or clears) the CRM of the tools.
pub fn set_crm_tools(host: &AgentHost, tools: Option<Arc<dyn CrmTools>>) {
    *host.tools().crm.write().unwrap_or_else(PoisonError::into_inner) = tools;
}

fn crm_tools(host: &AgentHost) -> Option<Arc<dyn CrmTools>> {
    host.tools().crm.read().unwrap_or_else(PoisonError::into_inner).clone()
}

const IDENTIFIER: usize = 128;
const LIMIT_NAME: usize = 200;
const LIMIT_TEXT: usize = 500;
const LIMIT_NOTES: usize = 4_000;
const LIMIT_LABEL: usize = 80;
const LIMIT_REASON: usize = 1_000;
const LIMIT_CUSTOMER_TAGS: usize = 50;
const LIMIT_PAYMENT_IDS: usize = 500;
const LIMIT_SPLIT_PARTS: usize = 24;
const METHODS: &[&str] = &["stripe", "transfer", "crypto", "paypal", "cash"];
const EVERY: &[&str] = &["month", "quarter", "year", "once"];
const CHANGE_KINDS: &[&str] = &[
    "customer-create",
    "customer-update",
    "customer-tags",
    "plan-create",
    "plan-update",
    "plan-end",
    "payment-create",
    "payment-update",
    "payment-paid",
    "payment-split",
];

fn is_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(index, byte)| if index == 4 || index == 7 { *byte == b'-' } else { byte.is_ascii_digit() })
}

fn is_currency(text: &str) -> bool {
    text.len() == 3 && text.bytes().all(|byte| byte.is_ascii_alphabetic())
}

const DATE: Pattern = Pattern { matches: is_date, source: "/^\\d{4}-\\d{2}-\\d{2}$/u" };
const CURRENCY: Pattern = Pattern { matches: is_currency, source: "/^[A-Za-z]{3}$/u" };

fn id() -> Z {
    text(1, IDENTIFIER)
}
fn cursor() -> Z {
    text(1, 256)
}
fn limit() -> Z {
    int_range(1.0, 100.0).opt()
}
fn date() -> Z {
    Z::Regex(DATE, "Use YYYY-MM-DD.")
}
fn timestamp() -> Z {
    text(1, 64)
}
fn amount() -> Z {
    text(1, 40)
}
fn label() -> Z {
    trimmed(1, LIMIT_LABEL)
}
fn free_text() -> Z {
    text_max(LIMIT_TEXT)
}
fn method() -> Z {
    one_of(METHODS)
}
fn every() -> Z {
    one_of(EVERY)
}
fn currency() -> Z {
    Z::Regex(CURRENCY, "Use an ISO 4217 code, such as EUR.")
}
fn tags() -> Z {
    Z::array(trimmed(1, IDENTIFIER), None, Some(LIMIT_CUSTOMER_TAGS))
}

/// `customerFields`; `create` makes `name` and `currency` required and adds `tags`.
fn customer_fields(create: bool) -> Z {
    let name = trimmed(1, LIMIT_NAME);
    let mut shape = vec![
        ("name", if create { name } else { name.opt() }),
        ("contactName", free_text().opt()),
        ("contactEmail", free_text().opt()),
        ("phone", free_text().opt()),
        ("billingEmail", free_text().opt()),
        ("domain", free_text().opt()),
        ("taxId", free_text().opt()),
        ("address", free_text().opt()),
        ("stripeCustomerId", free_text().opt()),
        ("notes", text_max(LIMIT_NOTES).opt()),
        ("status", trimmed(1, IDENTIFIER).opt()),
        ("ownerAgentId", id().nullable().opt()),
        ("method", method().nullable().opt()),
        ("currency", if create { currency() } else { currency().opt() }),
    ];
    if create {
        shape.push(("tags", tags().opt()));
    }
    Z::strict(shape)
}

fn change_schema(kind: &'static str) -> Z {
    let tagged = |rest: Vec<(&'static str, Z)>| {
        let mut shape = vec![("kind", Z::Literal(kind))];
        shape.extend(rest);
        Z::strict(shape)
    };
    match kind {
        "customer-create" => tagged(vec![("customer", customer_fields(true))]),
        "customer-update" => tagged(vec![("customerId", id()), ("patch", customer_fields(false))]),
        "customer-tags" => tagged(vec![("customerId", id()), ("tags", tags())]),
        "plan-create" => tagged(vec![(
            "plan",
            Z::strict(vec![("customerId", id()), ("name", label()), ("amount", amount()), ("every", every()), ("startsOn", date())]),
        )]),
        "plan-update" => tagged(vec![
            ("planId", id()),
            ("patch", Z::strict(vec![("name", label().opt()), ("amount", amount().opt()), ("every", every().opt())])),
        ]),
        "plan-end" => tagged(vec![("planId", id()), ("endsOn", date())]),
        "payment-create" => tagged(vec![(
            "payment",
            Z::strict(vec![
                ("customerId", id()),
                ("label", label()),
                ("amount", amount()),
                ("dueOn", date()),
                ("method", method().nullable().opt()),
                ("paidAt", timestamp().nullable().opt()),
            ]),
        )]),
        "payment-update" => tagged(vec![
            ("paymentId", id()),
            (
                "patch",
                Z::strict(vec![
                    ("label", label().opt()),
                    ("amount", amount().opt()),
                    ("dueOn", date().opt()),
                    ("method", method().nullable().opt()),
                ]),
            ),
        ]),
        "payment-paid" => tagged(vec![
            ("paymentIds", Z::array(id(), Some(1), Some(LIMIT_PAYMENT_IDS))),
            ("paidAt", timestamp().nullable()),
        ]),
        _ => tagged(vec![
            ("paymentId", id()),
            ("parts", Z::array(Z::strict(vec![("amount", amount()), ("dueOn", date())]), Some(2), Some(LIMIT_SPLIT_PARTS))),
        ]),
    }
}

/// `changeSchema` (`z.discriminatedUnion("kind", ...)`) at `change`.
fn parse_change(value: Option<&Value>, issues: &mut Vec<Issue>) -> Option<Value> {
    let mut path = vec![Seg::Key("change".into())];
    let Some(object) = value.filter(|value| value.is_object()) else {
        Z::object(vec![]).parse(value, &mut path, issues);
        return None;
    };
    let Some(kind) = object.get("kind").and_then(Value::as_str).and_then(|kind| CHANGE_KINDS.iter().copied().find(|known| *known == kind))
    else {
        path.push(Seg::Key("kind".into()));
        issues.push(Issue {
            path,
            code: Code::InvalidUnion,
            message: "Invalid input".into(),
            string_too_big: None,
            fields: vec![
                ("code", json!("invalid_union")),
                ("errors", json!([])),
                ("note", json!("No matching discriminator")),
                ("discriminator", json!("kind")),
            ],
        });
        return None;
    };
    change_schema(kind).parse(Some(object), &mut path, issues).flatten()
}

fn schema(tool: &str) -> Z {
    match tool {
        "crm_find" => Z::strict(vec![
            ("query", trimmed(1, 200).opt()),
            ("status", trimmed(1, IDENTIFIER).opt()),
            ("tag", trimmed(1, IDENTIFIER).opt()),
            ("payment", one_of(&["late", "open", "paid-up"]).opt()),
            ("cursor", cursor().opt()),
            ("limit", limit()),
        ]),
        "crm_customer" => Z::strict(vec![("customerId", id())]),
        "crm_payments" => Z::strict(vec![
            ("state", one_of(&["open", "late"])),
            ("customerId", id().opt()),
            ("cursor", cursor().opt()),
            ("limit", limit()),
        ]),
        // `change` is checked by [`parse_change`].
        _ => Z::strict(vec![("change", Z::S(S::Any)), ("reason", trimmed(1, LIMIT_REASON))]),
    }
}

/// `schema.parse(args)` (`args ?? {}` for `crm_find`).
fn parse(tool: &str, arguments: Option<&Value>) -> Res<Value> {
    let empty = json!({});
    let value = match arguments {
        None | Some(Value::Null) if tool == "crm_find" => Some(&empty),
        other => other,
    };
    if tool != "crm_propose" {
        return schema(tool).safe_parse(value).map_err(|issues| errors::invalid(issues, false));
    }
    let mut issues = Vec::new();
    let change = if value.is_some_and(Value::is_object) {
        parse_change(value.and_then(|value| value.get("change")), &mut issues)
    } else {
        None
    };
    let parsed = schema(tool).safe_parse(value);
    match parsed {
        Ok(mut parsed) if issues.is_empty() => {
            parsed["change"] = change.unwrap_or(Value::Null);
            Ok(parsed)
        }
        Ok(_) => Err(errors::invalid(issues, false)),
        Err(more) => {
            issues.extend(more);
            Err(errors::invalid(issues, false))
        }
    }
}

/// `handleCrmTool(tool, args, crm, agentId, threadId, redact)`.
pub async fn handle(env: &HostEnv, params: &Value, sender: &str) -> Res<Value> {
    let tool = params.get("tool").and_then(Value::as_str).unwrap_or_default();
    let Some(crm) = crm_tools(env.host()) else { return Err(ToolError::Failed("The CRM is unavailable.".into())) };
    let input = parse(tool, params.get("arguments"))?;
    let answer = match tool {
        "crm_find" => crm.find(sender, input).await,
        "crm_customer" => crm.customer(sender, input["customerId"].as_str().unwrap_or_default()).await,
        "crm_payments" => crm.payments(sender, input).await,
        _ => {
            let thread_id = params.get("threadId").and_then(Value::as_str).unwrap_or_default();
            let thread_id = env.public_thread_id(sender, thread_id)?;
            let reason = input["reason"].as_str().unwrap_or_default().to_owned();
            crm.propose(sender, input["change"].clone(), reason, Some(thread_id)).await.map(|proposal_id| {
                json!({
                    "proposalId": proposal_id,
                    "status": "pending",
                    "next": "An owner or admin approves or rejects it on the CRM page. Do not propose it again.",
                })
            })
        }
    };
    match answer {
        Ok(value) => Ok(tool_result(&value)),
        Err(CrmFailure::Refused(message)) => Ok(tool_failure(&env.redact_mcp(&message))),
        Err(CrmFailure::Failed(message)) => Err(ToolError::Failed(message)),
    }
}
