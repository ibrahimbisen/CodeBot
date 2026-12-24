use super::agent::{AgentToolCall, snapshot_text_result};
use super::protection::{AGENT_CODE_CARD_FILL, VIEW_CHANGED};
use super::secret::web_origin;
use super::text::{AppError, AppResult};
use super::{BoxFuture, BrowserApp, lock};
use regex::Regex;
use serde_json::{Value, json};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const FIELD_STATE: &str = include_str!("forms/field_state.js");
const CARD_DESCRIBE: &str = include_str!("forms/card_describe.js");
const CARD_FINGERPRINT: &str = include_str!("forms/card_fingerprint.js");
const CARD_SELECT: &str = include_str!("forms/card_select.js");
const CARD_CHECK: &str = include_str!("forms/card_check.js");
const CARD_OPTION: &str = include_str!("forms/card_option.js");
const DEFAULT_LIMIT_MS: u64 = 10_000;
const SNAPSHOT_LIMIT: Duration = Duration::from_secs(10);
const STALE_REFS: &str = "Stale browser references. Take a fresh snapshot before acting.";
const NO_CARD: &str = "No saved card has this id. Call list_vault_items.";
const NOT_APPROVED: &str = "The owner did not approve this card fill. Ask the user, or use request_takeover.";
const CARD_PAGE_CHANGED: &str = "The card page changed. Take a fresh snapshot.";
const CARD_PAGE_CHANGED_IN_APPROVAL: &str = "The card page changed during the approval. Take a fresh snapshot.";
const CARD_NEEDS_HTTPS: &str = "Card fill needs an HTTPS page. Use request_takeover.";
const CARD_FIELDS: [&str; 6] = ["number", "securityCode", "expiry", "expMonth", "expYear", "nameOnCard"];

pub struct CardSecret {
    pub number: String,
    pub security_code: String,
    pub exp_month: u32,
    pub exp_year: u32,
    pub name_on_card: String,
}

pub trait CardVault: Send + Sync {
    fn card(&self, id: &str) -> Option<CardSecret>;
    fn approved(&self, id: &str, page: &str, frames: &[String]) -> bool;
    fn approve(&self, id: &str, page: &str, frames: &[String]) -> BoxFuture<Result<bool, String>>;
}

fn limit_of(args: &Value) -> Duration {
    Duration::from_millis(args.get("timeoutMs").and_then(Value::as_u64).unwrap_or(DEFAULT_LIMIT_MS).max(1))
}

#[derive(Default)]
struct Progress {
    confirmed: Vec<usize>,
    failed: Option<usize>,
    uncertain: Option<usize>,
}

struct FieldText {
    target: Value,
    text: String,
}

struct FieldRun<'a> {
    app: &'a BrowserApp,
    call: &'a AgentToolCall,
    tab_id: &'a str,
    host_id: String,
    origin: String,
    documents: u64,
    deadline: Instant,
}

impl FieldRun<'_> {
    fn check(&self) -> Result<(), &'static str> {
        if Instant::now() >= self.deadline {
            return Err("deadline");
        }
        self.same_document()?;
        self.app.require_tool_tab(self.call, self.tab_id, true).map_err(|_| "policy_changed")
    }

    fn same_document(&self) -> Result<(), &'static str> {
        match lock(&self.app.state).tab(self.tab_id) {
            None => Err("tab_closed"),
            Some(tab) if tab.documents != self.documents => Err("document_changed"),
            Some(_) => Ok(()),
        }
    }

    async fn state(&self, target: &Value, function_args: Value, extra: Value) -> Result<String, &'static str> {
        let mut params = json!({ "tabId": self.host_id, "target": target, "function": FIELD_STATE, "args": function_args });
        if let (Some(params), Value::Object(extra)) = (params.as_object_mut(), extra) {
            params.extend(extra);
        }
        let answer = self.app.host_call("nodeCall", params).await.map_err(|_| "input_failed")?;
        answer["value"].as_str().map(str::to_string).ok_or("target_changed")
    }

    async fn prepare(&self, field: &FieldText) -> Result<String, &'static str> {
        self.check()?;
        let resolved = self.app.host_call("resolveTarget", json!({ "tabId": self.host_id, "target": field.target })).await;
        let resolved = resolved.map_err(|error| if error.message.starts_with("Stale browser reference") { "stale_snapshot" } else { "invalid_target" })?;
        if !resolved["targetId"].is_null() {
            return Err("invalid_target");
        }
        self.state(&field.target, json!([null, self.origin, false, null, false]), json!({})).await.map_err(|_| "invalid_target")
    }

    async fn write(&self, field: &FieldText, before: &str, progress: &Mutex<Progress>, index: usize) -> Result<(), &'static str> {
        let args = |select: bool, text: Option<&str>, active: bool| json!([before, self.origin, select, text, active]);
        self.check()?;
        self.state(&field.target, args(false, None, false), json!({})).await?;
        self.state(&field.target, args(true, None, false), json!({ "focus": true })).await?;
        self.check()?;
        self.state(&field.target, args(false, None, true), json!({})).await?;
        self.check()?;
        lock(progress).uncertain = Some(index);
        if !field.text.is_empty() {
            self.state(&field.target, args(false, None, true), json!({ "insertText": field.text })).await?;
        } else if !is_empty_state(before) {
            self.app.host_call("press", json!({ "tabId": self.host_id, "key": "Backspace" })).await.map_err(|_| "input_failed")?;
        }
        self.same_document()?;
        self.state(&field.target, args(false, Some(&field.text), false), json!({})).await?;
        self.same_document()
    }

    async fn run(&self, fields: &[FieldText], progress: &Mutex<Progress>) -> Result<(), &'static str> {
        let mut before = Vec::with_capacity(fields.len());
        for (index, field) in fields.iter().enumerate() {
            lock(progress).failed = Some(index);
            before.push(self.prepare(field).await?);
        }
        for (index, field) in fields.iter().enumerate() {
            lock(progress).failed = Some(index);
            self.write(field, &before[index], progress, index).await?;
            let mut progress = lock(progress);
            progress.confirmed.push(index);
            progress.uncertain = None;
        }
        lock(progress).failed = None;
        Ok(())
    }
}

fn is_empty_state(state: &str) -> bool {
    serde_json::from_str::<Value>(state).is_ok_and(|state| state[1] == "")
}

fn field_texts(args: &Value) -> Vec<FieldText> {
    let revision = &args["revision"];
    let fields = args["fields"].as_array().into_iter().flatten();
    fields
        .map(|field| FieldText {
            target: json!({ "kind": "ref", "ref": field["ref"], "revision": revision }),
            text: field["text"].as_str().unwrap_or_default().to_string(),
        })
        .collect()
}

fn fields_result(tab_id: &str, progress: &Progress, input_completed: bool, reason: Option<&str>, snapshot: Option<Value>) -> Value {
    let status = match reason {
        None => "completed",
        Some(_) if input_completed => "snapshot_failed",
        Some(_) if !progress.confirmed.is_empty() || progress.uncertain.is_some() => "partial",
        Some(_) => "refused",
    };
    let mut result = json!({
        "tabId": tab_id,
        "status": status,
        "inputCompleted": input_completed,
        "confirmed": progress.confirmed,
        "failedIndex": progress.failed,
        "uncertainIndex": progress.uncertain,
    });
    if let Some(reason) = reason {
        result["reason"] = json!(reason);
    }
    if let Some(snapshot) = snapshot {
        result["snapshot"] = snapshot;
    }
    result
}

#[derive(Debug, Clone, PartialEq)]
struct CardField {
    name: &'static str,
    target: Value,
    select: bool,
    text: String,
    fingerprint: String,
}

fn accepts(field: &str, description: &Value) -> bool {
    let kind = description["type"].as_str().unwrap_or_default();
    match description["tag"].as_str() {
        Some("select") => description["multiple"] != json!(true) && matches!(field, "expMonth" | "expYear"),
        Some("input") => matches!(kind, "" | "text" | "tel" | "number" | "password" | "search"),
        _ => false,
    }
}

fn expiry_text(month: &str, year: &str, placeholder: &str, max_length: i64) -> String {
    static LETTERS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^mm(\s*[/\-.]?\s*)([a-z]{4}|[a-z]{2})$").expect("regex"));
    static EXAMPLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]{2}(\s*[/\-.]?\s*)([0-9]{4}|[0-9]{2})$").expect("regex"));
    let short = &year[year.len().saturating_sub(2)..];
    let placeholder = placeholder.trim().to_lowercase();
    let one_letter = |letters: &str| letters.chars().all(|letter| letters.starts_with(letter));
    if let Some(found) = LETTERS.captures(&placeholder).filter(|found| one_letter(&found[2])).or_else(|| EXAMPLE.captures(&placeholder)) {
        return format!("{month}{}{}", &found[1], if found[2].len() == 4 { year } else { short });
    }
    match max_length {
        4 => format!("{month}{short}"),
        6 => format!("{month}{year}"),
        7 => format!("{month}/{year}"),
        _ => format!("{month}/{short}"),
    }
}

fn card_text(field: &str, card: &CardSecret, description: &Value) -> Option<String> {
    static SHORT_YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^\s*(?:yy|aa|jj|[0-9]{2})\s*$").expect("regex"));
    let month = format!("{:02}", card.exp_month);
    let year = card.exp_year.to_string();
    let placeholder = description["placeholder"].as_str().unwrap_or_default();
    let max_length = description["maxLength"].as_i64().unwrap_or(-1);
    let text = match field {
        "number" => card.number.chars().filter(char::is_ascii_digit).collect(),
        "securityCode" => card.security_code.clone(),
        "nameOnCard" => card.name_on_card.trim().to_string(),
        "expMonth" => month,
        "expYear" if max_length == 2 || SHORT_YEAR.is_match(placeholder) => year[year.len().saturating_sub(2)..].to_string(),
        "expYear" => year,
        _ => expiry_text(&month, &year, placeholder, max_length),
    };
    (!text.is_empty()).then_some(text)
}

enum CardFill {
    NeedsApproval { page: String, frames: Vec<String> },
    Filled { filled: Vec<&'static str>, unconfirmed: Vec<&'static str>, snapshot: Value },
}

struct CardRun<'a> {
    app: &'a BrowserApp,
    tab_id: &'a str,
    host_id: &'a str,
    card: &'a CardSecret,
    documents: u64,
    deadline: Instant,
}

struct CardPlan {
    page: String,
    frames: Vec<String>,
    fields: Vec<CardField>,
    served_by_worker: bool,
}

impl CardRun<'_> {
    fn check(&self) -> AppResult<()> {
        if Instant::now() >= self.deadline {
            return Err(AppError::new("Browser fill_card timed out."));
        }
        if lock(&self.app.state).tab(self.tab_id).is_none_or(|tab| tab.documents != self.documents) {
            return Err(AppError::new(CARD_PAGE_CHANGED));
        }
        Ok(())
    }

    async fn call(&self, target: &Value, function: &str, args: Value, text: Option<&str>) -> AppResult<Value> {
        let mut params = json!({ "tabId": self.host_id, "target": target, "function": function, "args": args });
        if let Some(text) = text {
            params["focus"] = json!(true);
            params["insertText"] = json!(text);
        }
        Ok(self.app.host_call("nodeCall", params).await?["value"].take())
    }

    fn check_origin(&self, origin: &str, page: &str) -> AppResult<()> {
        let origins = [origin.to_string(), page.to_string()];
        if self.app.agent_code_reaches(self.tab_id, &origins) {
            return Err(AppError::new(AGENT_CODE_CARD_FILL));
        }
        origins.iter().try_for_each(|origin| self.app.require_isolated(self.tab_id, origin))
    }

    async fn plan(&self, targets: &Value) -> AppResult<CardPlan> {
        let address = self.app.host_call("url", json!({ "tabId": self.host_id })).await?;
        let page = address["url"].as_str().and_then(web_origin).filter(|origin| origin.starts_with("https://"));
        let page = page.ok_or_else(|| AppError::new(CARD_NEEDS_HTTPS))?;
        let mut plan = CardPlan { page, frames: vec![], fields: vec![], served_by_worker: false };
        let mut places: Vec<String> = Vec::new();
        for name in CARD_FIELDS {
            let Some(target) = targets.get(name).filter(|target| !target.is_null()) else { continue };
            let refused = |why: &str| AppError::new(format!("The {name} target {why}"));
            self.check()?;
            let description = self.call(target, CARD_DESCRIBE, json!([]), None).await?;
            if description["connected"] != json!(true) {
                return Err(refused("is unavailable here. Take a fresh snapshot, or use request_takeover."));
            }
            if description["secure"] != json!(true) {
                return Err(refused("is not in an HTTPS page. Use request_takeover."));
            }
            let origin = description["origin"].as_str().unwrap_or_default().to_string();
            self.check_origin(&origin, &plan.page)?;
            plan.served_by_worker |= description["network"] != json!(true);
            if !plan.frames.contains(&origin) {
                plan.frames.push(origin.clone());
            }
            if description["disabled"] == json!(true) || !accepts(name, &description) {
                return Err(refused("is not an enabled field that takes this value."));
            }
            if description["sendsGet"] == json!(true) && matches!(name, "number" | "securityCode") {
                return Err(refused("is in a form that sends its fields in the page address. Use request_takeover."));
            }
            let text = card_text(name, self.card, &description)
                .ok_or_else(|| refused("has no saved value on this card. Leave it to the user with request_takeover."))?;
            let fingerprint = self.call(target, CARD_FINGERPRINT, json!([]), None).await?;
            let fingerprint = fingerprint.as_str().ok_or_else(|| refused("is unavailable. Take a fresh snapshot."))?.to_string();
            let place = format!("{origin} {fingerprint} {}", description["place"].as_str().unwrap_or_default());
            if places.contains(&place) {
                return Err(AppError::new("Each card field needs its own target."));
            }
            places.push(place);
            plan.fields.push(CardField { name, target: target.clone(), select: description["tag"] == "select", text, fingerprint });
        }
        Ok(plan)
    }

    async fn write(&self, fields: &[CardField], filled: &mut Vec<&'static str>, unconfirmed: &mut Vec<&'static str>) -> AppResult<()> {
        for field in fields {
            self.check()?;
            if field.select {
                let kind = if field.name == "expYear" { "year" } else { "month" };
                self.call(&field.target, CARD_OPTION, json!([kind, self.card.exp_month, self.card.exp_year, field.fingerprint]), None).await?;
                filled.push(field.name);
                continue;
            }
            self.call(&field.target, CARD_SELECT, json!([field.fingerprint]), Some(&field.text)).await?;
            filled.push(field.name);
            let holds = self.call(&field.target, CARD_CHECK, json!([field.text, field.name != "nameOnCard"]), None).await;
            if holds.ok() != Some(json!(true)) {
                unconfirmed.push(field.name);
            }
        }
        Ok(())
    }
}

impl BrowserApp {
    pub(super) async fn agent_fill_fields(&self, call: &AgentToolCall, tab_id: &str) -> AppResult<Value> {
        let fields = field_texts(&call.args);
        let deadline = Instant::now() + limit_of(&call.args);
        let progress = Mutex::new(Progress::default());
        let (texts, reached) = (&fields, &progress);
        let work = self.enqueue(tab_id, |host_id| async move {
            let address = self.host_call("url", json!({ "tabId": host_id })).await?;
            let origin = address["url"].as_str().and_then(|url| url::Url::parse(url).ok()).map(|url| url.origin().ascii_serialization());
            let documents = lock(&self.state).tab(tab_id).map_or(0, |tab| tab.documents);
            let run = FieldRun { app: self, call, tab_id, host_id, origin: origin.unwrap_or_default(), documents, deadline };
            Ok(run.run(texts, reached).await)
        });
        let ended = tokio::time::timeout_at(deadline.into(), self.or_dialog(tab_id, work)).await;
        let gone = lock(&self.state).tab(tab_id).is_none();
        let outcome = match ended {
            _ if gone => Err("tab_closed"),
            Err(_) => Err("deadline"),
            Ok(Ok(Ok(outcome))) => outcome,
            Ok(_) => Err("input_failed"),
        };
        let mut snapshot = None;
        let mut reason = outcome.err();
        let input_completed = reason.is_none();
        if input_completed {
            let read = self.agent_snapshot(call, tab_id, Some(deadline.saturating_duration_since(Instant::now())));
            match tokio::time::timeout(SNAPSHOT_LIMIT, read).await {
                Ok(Ok(read)) => snapshot = Some(read),
                Ok(Err(_)) => reason = Some("snapshot_failed"),
                Err(_) => reason = Some("deadline"),
            }
        }
        let result = fields_result(tab_id, &lock(&progress), input_completed, reason, snapshot);
        let mut answer = snapshot_text_result(&result);
        answer["success"] = json!(reason.is_none());
        Ok(answer)
    }

    async fn fill_card_once(&self, call: &AgentToolCall, tab_id: &str, card: &CardSecret, vault: &dyn CardVault) -> AppResult<CardFill> {
        let card_id = call.args["cardId"].as_str().unwrap_or_default();
        let deadline = Instant::now() + limit_of(&call.args);
        let work = self.enqueue(tab_id, |host_id| async move {
            let documents = lock(&self.state).tab(tab_id).map_or(0, |tab| tab.documents);
            let run = CardRun { app: self, tab_id, host_id: &host_id, card, documents, deadline };
            let plan = run.plan(&call.args["targets"]).await?;
            if self.agent_code_can_read(tab_id, &host_id, &plan.frames, plan.served_by_worker).await {
                return Err(AppError::new(AGENT_CODE_CARD_FILL));
            }
            if !vault.approved(card_id, &plan.page, &plan.frames) {
                return Ok(CardFill::NeedsApproval { page: plan.page, frames: plan.frames });
            }
            self.discard_recording(&host_id).await;
            run.check()?;
            self.host_call("cardFilled", json!({ "tabId": host_id, "number": card.number, "securityCode": card.security_code })).await?;
            if let Some(tab) = lock(&self.state).tab_mut(tab_id) {
                tab.filled_card = true;
                tab.preview = None;
            }
            self.end_remote_views(&host_id, VIEW_CHANGED);
            let (mut filled, mut unconfirmed) = (Vec::new(), Vec::new());
            if let Err(error) = run.write(&plan.fields, &mut filled, &mut unconfirmed).await {
                let names = if filled.is_empty() { "none".to_string() } else { filled.join(", ") };
                let why = self.scrub(Some(&host_id), &error.message).await;
                return Err(AppError::new(format!("Card fill stopped. Filled fields: {names}. Read the page before you continue. {why}")));
            }
            let snapshot = self.read_page(call, tab_id, &host_id, Some(SNAPSHOT_LIMIT)).await?.snapshot;
            Ok(CardFill::Filled { filled, unconfirmed, snapshot })
        });
        self.unless_dialog(call, tab_id, work).await
    }

    pub(super) async fn agent_fill_card(&self, call: &AgentToolCall, tab_id: &str) -> AppResult<Value> {
        let card_id = call.args["cardId"].as_str().unwrap_or_default();
        let vault = call.cards.as_ref().ok_or_else(|| AppError::new(NO_CARD))?;
        let card = vault.card(card_id).ok_or_else(|| AppError::new(NO_CARD))?;
        let mut fill = self.fill_card_once(call, tab_id, &card, vault.as_ref()).await?;
        if let CardFill::NeedsApproval { page, frames } = &fill {
            if !vault.approve(card_id, page, frames).await.map_err(AppError::new)? {
                return Err(AppError::new(NOT_APPROVED));
            }
            self.require_tool_tab(call, tab_id, false)?;
            fill = self.fill_card_once(call, tab_id, &card, vault.as_ref()).await?;
        }
        let CardFill::Filled { filled, unconfirmed, snapshot } = fill else {
            return Err(AppError::new(CARD_PAGE_CHANGED_IN_APPROVAL));
        };
        let mut result = json!({ "filled": filled });
        if !unconfirmed.is_empty() {
            result["unconfirmed"] = json!(unconfirmed);
        }
        result["snapshot"] = snapshot;
        Ok(snapshot_text_result(&result))
    }

    pub(super) async fn agent_act(&self, call: &AgentToolCall, tab_id: &str) -> AppResult<Value> {
        let action = &call.args["action"];
        let revision = self
            .enqueue(tab_id, |host_id| async move { self.host_call("pageStatus", json!({ "tabId": host_id })).await })
            .await?["revision"]
            .take();
        if revision != call.args["revision"] {
            return Err(AppError::new(STALE_REFS));
        }
        let target = json!({ "kind": "ref", "ref": action["ref"] });
        let (tool, args) = match action["type"].as_str().unwrap_or_default() {
            "click" => ("click", json!({ "target": target })),
            "type" => ("type", json!({ "target": target, "text": action["text"], "mode": "replace", "submit": action["submit"] == json!(true) })),
            "key" => ("press", json!({ "key": action["key"] })),
            "scroll" => ("scroll", json!({ "deltaY": action["deltaY"] })),
            direction => {
                self.unless_dialog(call, tab_id, self.agent_navigate(tab_id, &json!({ "direction": direction }))).await?;
                return Ok(snapshot_text_result(&self.agent_snapshot(call, tab_id, Some(SNAPSHOT_LIMIT)).await?));
            }
        };
        self.agent_action(call, tab_id, tool, &args, true).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card() -> CardSecret {
        CardSecret { number: "4242 4242 4242 4242".into(), security_code: "123".into(), exp_month: 4, exp_year: 2031, name_on_card: " Ada L ".into() }
    }

    fn input(placeholder: &str, max_length: i64) -> Value {
        json!({ "tag": "input", "type": "text", "placeholder": placeholder, "maxLength": max_length })
    }

    #[test]
    fn the_expiry_follows_the_form_of_the_field() {
        let text = |placeholder: &str, max: i64| card_text("expiry", &card(), &input(placeholder, max)).unwrap();
        assert_eq!(text("MM / YY", -1), "04 / 31");
        assert_eq!(text("mm/yyyy", -1), "04/2031");
        assert_eq!(text("MM.JJ", 5), "04.31");
        assert_eq!(text("12/28", -1), "04/31");
        assert_eq!(text("12-2028", -1), "04-2031");
        assert_eq!(text("", 4), "0431");
        assert_eq!(text("", 6), "042031");
        assert_eq!(text("", 7), "04/2031");
        assert_eq!(text("Expiration", -1), "04/31");
    }

    #[test]
    fn the_other_card_texts_are_plain() {
        let text = |field: &str, description: Value| card_text(field, &card(), &description);
        assert_eq!(text("number", input("", 19)).as_deref(), Some("4242424242424242"));
        assert_eq!(text("nameOnCard", input("", -1)).as_deref(), Some("Ada L"));
        assert_eq!(text("expYear", input("YY", -1)).as_deref(), Some("31"));
        assert_eq!(text("expYear", input("", 4)).as_deref(), Some("2031"));
        let empty = CardSecret { security_code: String::new(), ..card() };
        assert_eq!(card_text("securityCode", &empty, &input("", 3)), None);
    }

    #[test]
    fn a_field_takes_only_its_own_kind_of_value() {
        assert!(accepts("number", &input("", -1)));
        assert!(!accepts("number", &json!({ "tag": "select", "type": "select-one" })));
        assert!(accepts("expMonth", &json!({ "tag": "select", "type": "select-one", "multiple": false })));
        assert!(!accepts("number", &json!({ "tag": "input", "type": "checkbox" })));
        assert!(!accepts("nameOnCard", &json!({ "tag": "textarea", "type": "textarea" })));
    }

    #[test]
    fn the_result_says_how_far_the_fields_got() {
        let progress = |confirmed: Vec<usize>, uncertain: Option<usize>| Progress { confirmed, failed: Some(1), uncertain };
        let status = |progress: Progress, done: bool, reason: Option<&str>| fields_result("tab", &progress, done, reason, None)["status"].clone();
        assert_eq!(status(progress(vec![0, 1], None), true, None), "completed");
        assert_eq!(status(progress(vec![0, 1], None), true, Some("snapshot_failed")), "snapshot_failed");
        assert_eq!(status(progress(vec![0], None), false, Some("target_changed")), "partial");
        assert_eq!(status(progress(vec![], Some(0)), false, Some("deadline")), "partial");
        assert_eq!(status(progress(vec![], None), false, Some("invalid_target")), "refused");
    }
}
