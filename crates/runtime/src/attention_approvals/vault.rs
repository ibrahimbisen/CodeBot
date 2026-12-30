//! The Vault tools of `AttentionRegistry`: `listVaultItems`, `saveVaultItem`, `requestVaultItem`, `deleteVaultItem`,
//! `listVaultLogins`, and the approval of a card fill (`cardVault().approve`); with the pure helpers of the TS module
//! (`vaultChange`, `enteredVaultItem`, `websiteUrl`, `cardBrand`, `vaultClosedText`).
use super::registry::{
    AttentionPorts, AttentionRegistry, PortError, SurfacedUiBlock, str_of, vault_agent,
};
use super::{ApprovalFailure, AttentionFailure, AwaitOptions, ToolAnswer};
use crate::attention_prompts::{
    browser_takeover_error, get_string, text_with, vault_request_form_spec,
};
use crate::js_text::{is_js_space, js_trim};
use serde_json::{Map, Value, json};
use url::Url;

const VAULT_UNAVAILABLE: &str = "No Vault is available on this computer. Ask the user.";
const NO_LOGIN_FOR_SITE: &str = "No saved login is for the site of this page. A login fits only the site of a website saved in it, with its subdomains, and a sign-in page can be on a different site than the service. When the user says that a login for this account is saved, tell them what to check. In a password manager: add the address of this sign-in page as a website of the login, and keep the login where they share logins with CodeBot; the page of each password manager in Marketplace shows where. In the CodeBot Vault, a login has one website: save a second login for the address of this sign-in page in Server settings > Vault, and let this agent use the login under Agents. Until then, continue as for a site with no saved login.";
const VAULT_LOGIN_ADD_FIELDS: &str = "A new login needs website and password. When you do not have the password, call request_vault_item kind=login.";
const VAULT_PASSWORD_EXTERNAL_REFUSED: &str = "You cannot save a password in an external chat. Ask the user to add it in Server settings > Vault.";
const VAULT_PASSWORD_PERSON_ONLY: &str = "Only a person's message, in your CodeBot chat or a thread they opened, can save a password or a two-step key. Ask the user to add it in Server settings > Vault.";
const VAULT_TWO_STEP_KEY_INVALID: &str = "twoStepKey is not an authenticator setup key. Give the base32 key (at least 16 characters) or the otpauth://totp/ link that the site shows with its QR code.";
const VAULT_CARD_ADD_REFUSED: &str = "You cannot add a card: its number comes only from the user. Call request_vault_item kind=card. In a Slack, Discord or Telegram chat, ask the user to add it in Server settings > Vault.";
const CONTACT_FIELDS: [&str; 10] = [
    "label",
    "fullName",
    "address",
    "address2",
    "city",
    "region",
    "postalCode",
    "country",
    "phone",
    "email",
];

/// `VAULT_FIELDS[kind]`.
fn vault_fields(kind: &str) -> &'static [&'static str] {
    match kind {
        "contact" => &CONTACT_FIELDS,
        "login" => &["website", "username", "password", "twoStepKey"],
        _ => &[
            "label",
            "nameOnCard",
            "expMonth",
            "expYear",
            "billingContactId",
        ],
    }
}

/// `websiteUrl(value)` of `password-vault.ts`: the address, with `https://` when it has no scheme.
pub fn website_url(value: &str) -> Option<Url> {
    let trimmed = js_trim(value);
    if trimmed.is_empty() {
        return None;
    }
    if has_scheme(trimmed) {
        Url::parse(trimmed).ok()
    } else {
        Url::parse(&format!("https://{trimmed}")).ok()
    }
}

/// `/^[a-z][a-z0-9+.-]*:\/\//iu`.
fn has_scheme(text: &str) -> bool {
    let mut chars = text.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    let rest = chars.as_str();
    let scheme_end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')))
        .unwrap_or(rest.len());
    rest[scheme_end..].starts_with("://")
}

/// `isWebProtocol(url)`.
fn is_web_protocol(url: &Url) -> bool {
    matches!(url.scheme(), "https" | "http")
}

/// `cardBrand(number)` of `ipc-vault.ts`.
pub fn card_brand(number: &str) -> Option<&'static str> {
    let d: Vec<u32> = number
        .chars()
        .take(4)
        .map(|c| c.to_digit(10).unwrap_or(99))
        .collect();
    let at = |i: usize| d.get(i).copied().unwrap_or(99);
    if at(0) == 4 {
        return Some("visa");
    }
    let two = at(0) * 10 + at(1);
    let mastercard = (51..=55).contains(&two)
        || (at(0) == 2
            && match at(1) {
                2 => (2..=9).contains(&at(2)),
                3..=6 => at(2) <= 9,
                7 => at(2) <= 1 || (at(2) == 2 && at(3) == 0),
                _ => false,
            });
    if mastercard {
        return Some("mastercard");
    }
    if two == 34 || two == 37 {
        return Some("amex");
    }
    let discover = number.starts_with("6011")
        || number.starts_with("65")
        || (number.starts_with("64") && (4..=9).contains(&at(2)));
    discover.then_some("discover")
}

/// `vaultClosedText(status)` of `vault-items.ts`.
pub fn vault_closed_text(status: Option<&str>) -> &'static str {
    match status {
        Some("unavailable") => {
            "The Vault is closed, because the secret storage of this computer did not answer. Tell the user to open Server settings > Vault, which shows what to do."
        }
        Some("unreadable") => {
            "The Vault is closed, because CodeBot cannot decrypt the Vault file on this computer. Tell the user to open Server settings > Vault, which shows what to do. Only the user decides to reset the Vault, because a reset deletes all its items."
        }
        _ => VAULT_UNAVAILABLE,
    }
}

/// JS truth of a value.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// `enteredExpiry(text)`: `{ expMonth, expYear }`; `NaN` (here `null`) when the text is not `MM/YY` or `MM/YYYY`.
fn entered_expiry(text: &str) -> (Value, Value) {
    let invalid = (Value::Null, Value::Null);
    let text = js_trim(text);
    let Some((month, year)) = text.split_once('/') else {
        return invalid;
    };
    let month = month.trim_end_matches(is_js_space);
    let year = year.trim_start_matches(is_js_space);
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    if !digits(month) || month.len() > 2 || !digits(year) || !matches!(year.len(), 2 | 4) {
        return invalid;
    }
    let month: u64 = month.parse().unwrap_or(0);
    let year: u64 = year.parse().unwrap_or(0);
    (
        json!(month),
        json!(if year < 100 { 2000 + year } else { year }),
    )
}

/// `enteredVaultItem(kind, values)`: the item of an answered Vault form, or `None` when the form is empty.
pub fn entered_vault_item(kind: &str, values: &Value) -> Option<Value> {
    let text = |id: &str| {
        values
            .get(id)
            .and_then(Value::as_str)
            .map(|v| js_trim(v).to_string())
            .unwrap_or_default()
    };
    match kind {
        "login" => {
            if text("website").is_empty() && !truthy(values.get("password")) {
                return None;
            }
            Some(json!({
                "kind": kind,
                "id": null,
                "website": text("website"),
                "username": text("username"),
                "notes": "",
                "password": values.get("password").and_then(Value::as_str).unwrap_or(""),
            }))
        }
        "card" => {
            if text("number").is_empty() {
                return None;
            }
            let (month, year) = entered_expiry(&text("expiry"));
            let code = text("securityCode");
            Some(json!({
                "kind": kind,
                "id": null,
                "label": text("label"),
                "nameOnCard": text("nameOnCard"),
                "expMonth": month,
                "expYear": year,
                "billingContactId": null,
                "number": text("number"),
                "securityCode": if code.is_empty() { Value::Null } else { json!(code) },
            }))
        }
        "contact" => {
            let mut item = Map::new();
            item.insert("kind".into(), json!(kind));
            item.insert("id".into(), Value::Null);
            let mut any = false;
            for field in CONTACT_FIELDS {
                let value = text(field);
                any |= !value.is_empty();
                item.insert(field.into(), json!(value));
            }
            any.then_some(Value::Object(item))
        }
        _ => None,
    }
}

/// Copies the keys of `args` that are present into `out`, in the order given.
fn copy_present(out: &mut Map<String, Value>, args: &Value, keys: &[&str]) {
    for key in keys {
        if let Some(value) = args.get(*key) {
            out.insert((*key).into(), value.clone());
        }
    }
}

fn trimmed_truthy(args: &Value, key: &str) -> bool {
    args.get(key)
        .and_then(Value::as_str)
        .is_some_and(|v| !js_trim(v).is_empty())
}

/// `vaultChange(args)`: the change to save, or the text that refuses it. `valid_key` is `normalizeTwoStepKey(key) !== null`.
pub fn vault_change(
    args: &Value,
    valid_key: &mut dyn FnMut(&str) -> bool,
) -> Result<Value, String> {
    let kind = str_of(args, "kind");
    let allowed = vault_fields(kind);
    if let Some(map) = args.as_object()
        && let Some((key, _)) = map
            .iter()
            .find(|(key, _)| *key != "kind" && *key != "id" && !allowed.contains(&key.as_str()))
    {
        return Err(format!(
            "{key} is not a field of a {kind}. Its fields are: {}.",
            allowed.join(", ")
        ));
    }
    let has_id = truthy(args.get("id"));
    if kind == "login" {
        if let Some(key) = args
            .get("twoStepKey")
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty())
            && !valid_key(key)
        {
            return Err(VAULT_TWO_STEP_KEY_INVALID.into());
        }
        if has_id {
            if args.get("website").is_some() {
                return Err(
                    "A saved login keeps its website. Omit website, or omit id to add a login."
                        .into(),
                );
            }
            let mut change = Map::new();
            change.insert("kind".into(), json!("login"));
            copy_present(
                &mut change,
                args,
                &["id", "username", "password", "twoStepKey"],
            );
            return Ok(Value::Object(change));
        }
        if !trimmed_truthy(args, "website") || !trimmed_truthy(args, "password") {
            return Err(VAULT_LOGIN_ADD_FIELDS.into());
        }
        let url = website_url(str_of(args, "website"));
        let Some(url) =
            url.filter(|u| is_web_protocol(u) && u.host_str().is_some_and(|h| !h.is_empty()))
        else {
            return Err("website must be an HTTP or HTTPS website, such as example.com or http://192.168.1.1.".into());
        };
        let mut change = Map::new();
        change.insert("kind".into(), json!("newLogin"));
        change.insert(
            "login".into(),
            json!({
                "origin": url.origin().ascii_serialization(),
                "username": args.get("username").and_then(Value::as_str).unwrap_or(""),
                "password": args["password"],
            }),
        );
        if let Some(key) = args.get("twoStepKey").filter(|k| truthy(Some(k))) {
            change.insert("twoStepKey".into(), key.clone());
        }
        return Ok(Value::Object(change));
    }
    if kind == "card" {
        if !has_id {
            return Err(VAULT_CARD_ADD_REFUSED.into());
        }
        let mut change = Map::new();
        change.insert("kind".into(), json!("card"));
        copy_present(
            &mut change,
            args,
            &[
                "id",
                "label",
                "nameOnCard",
                "expMonth",
                "expYear",
                "billingContactId",
            ],
        );
        return Ok(Value::Object(change));
    }
    let mut fields = Map::new();
    copy_present(&mut fields, args, &CONTACT_FIELDS);
    if !has_id && !CONTACT_FIELDS.iter().any(|f| trimmed_truthy(args, f)) {
        return Err("Give at least one contact field.".into());
    }
    let mut change = Map::new();
    change.insert("kind".into(), json!("contact"));
    copy_present(&mut change, args, &["id"]);
    change.insert("fields".into(), Value::Object(fields));
    Ok(Value::Object(change))
}

/// `vaultFailure(action, failure)`.
fn vault_failure(action: &str, failure: &PortError) -> Value {
    if failure.plain {
        browser_takeover_error(Some(&failure.message))
    } else {
        browser_takeover_error(Some(&format!("The Vault item could not be {action}d.")))
    }
}

fn text_result(value: &Value) -> Value {
    json!({ "success": true, "contentItems": [{ "type": "inputText", "text": serde_json::to_string(value).unwrap_or_default() }] })
}

/// `vaultResult({ status, ...item })`.
fn vault_result(status: &str, item: &Value) -> Value {
    let mut value = Map::new();
    value.insert("status".into(), json!(status));
    if let Some(map) = item.as_object() {
        for (key, field) in map {
            value.insert(key.clone(), field.clone());
        }
    }
    text_result(&Value::Object(value))
}

/// `attentionStep(() => parseBrowserToolCall(tool, args))` and the check that it is that tool: the parsed arguments.
fn parse_call(
    ports: &mut dyn AttentionPorts,
    tool: &str,
    arguments: &Value,
    invalid: &str,
) -> Result<Value, AttentionFailure> {
    let call = ports
        .parse_browser_tool_call(tool, arguments)
        .map_err(ApprovalFailure::Failed)?;
    if str_of(&call, "tool") != tool {
        return Err(ApprovalFailure::Failed(invalid.to_string()));
    }
    Ok(call.get("args").cloned().unwrap_or(Value::Null))
}

/// `params.ownerAgentId` when it is a non-empty string.
fn owner_agent(params: &Value) -> Option<String> {
    get_string(params, "ownerAgentId")
        .filter(|a| !a.is_empty())
        .map(str::to_string)
}

/// The start of an agent's Vault delete ([`AttentionRegistry::delete_vault_item_start`]).
#[derive(Debug, Clone, PartialEq)]
pub enum DeleteStart {
    /// Answered at once with this tool result (no Vault, no such item, ...). Nothing was deleted.
    Done(Value),
    /// The approval was decided without asking (the request was aborted): only `accept` may delete.
    Decided(String),
    /// The approval waits for the owner: its decision comes to [`super::ApprovalPorts::tool_decided`].
    Waiting,
}

/// The tool result of a Vault delete that the owner did not accept: nothing was deleted.
pub fn delete_refused(decision: &str) -> Value {
    browser_takeover_error(Some(if decision == "decline" {
        "The user said no, so nothing was deleted. Do not delete this item again unless the user asks you to."
    } else {
        "Nobody approved the delete, so nothing was deleted. Tell the user and ask again only if they still want it."
    }))
}

/// The text of the approval card of a Vault delete: the kind, the title and the site; never a secret.
fn delete_reason(kind: &str, item: &Value) -> String {
    let text = |key: &str| get_string(item, key).filter(|t| !t.is_empty());
    let (title, site) = match kind {
        "login" => (text("username").map(str::to_string), text("website")),
        "card" => (
            text("label")
                .map(str::to_string)
                .or_else(|| text("last4").map(|last4| format!("\u{2022}\u{2022}\u{2022}\u{2022} {last4}"))),
            None::<&str>,
        ),
        _ => (
            text("label").or_else(|| text("fullName")).or_else(|| text("email")).map(str::to_string),
            None::<&str>,
        ),
    };
    let mut reason = format!("An agent wants to delete a Vault {kind}");
    if let Some(title) = title {
        reason.push_str(&format!(": {title}"));
    }
    if let Some(site) = site {
        reason.push_str(&format!(" ({site})"));
    }
    reason.push_str(". It is deleted only when you approve.");
    reason
}

/// The start of a card fill approval (`cardVault(...).approve`).
#[derive(Debug, Clone, PartialEq)]
pub enum CardFillStart {
    /// The registry has no Vault, or the call has no owner agent (`cardVault` is `undefined`).
    NoVault,
    /// Answered at once: `false` (no such card, or the approval was declined without asking).
    Refused,
    /// The approval was decided without asking: give its decision to [`card_fill_approve_finish`].
    Decided(String),
    /// The approval waits for the owner: its decision comes to [`super::ApprovalPorts::tool_decided`] (and
    /// [`AttentionRegistry::take_decisions`]); give it to [`card_fill_approve_finish`].
    Waiting,
}

/// The second half of `cardVault(...).approve`: with the decision of the owner, records the approval of the card fill.
/// For a [`CardFillStart::Waiting`] start, call it from [`super::ApprovalPorts::tool_decided`] (where the TS resumes).
pub fn card_fill_approve_finish(
    ports: &mut dyn AttentionPorts,
    decision: &str,
    card_id: &str,
    page: &str,
    frames: &[String],
) -> Result<bool, PortError> {
    if decision != "accept" {
        return Ok(false);
    }
    ports.vault_approve_card_fill(card_id, page, frames)?;
    Ok(true)
}

pub enum LoginList {
    Answer(Value),
    Page {
        origin: String,
        agent_id: Option<String>,
    },
}

pub fn login_list_answer(listed: Result<Option<Vec<Value>>, PortError>) -> Value {
    let listed = listed.map(|logins| logins.map(Value::from));
    let unreadable = listed.as_ref().err().and_then(|f| f.sources.clone());
    if listed.is_err() && unreadable.is_none() {
        return browser_takeover_error(Some(
            "The shared password vault could not be read. Use submit_secret without loginId.",
        ));
    }
    let logins = match listed {
        Err(failure) => Some(failure.logins.map_or_else(|| json!([]), |logins| *logins)),
        Ok(logins) => logins,
    };
    let answer = match (unreadable, logins) {
        (Some(sources), logins) => json!({
            "connected": true,
            "logins": logins,
            "unreadable": sources,
            "next": format!("CodeBot could not read the saved logins of {}, so this list can be incomplete. Tell the user which of them could not be read: the page of each password manager in Marketplace shows what to do. Use a listed login only when it is the account for the task; else use submit_secret without loginId.", sources.join(", ")),
        }),
        (None, None) => json!({
            "connected": false,
            "logins": [],
            "next": "No password vault is connected. Use submit_secret without loginId.",
        }),
        (None, Some(logins)) if logins.as_array().is_some_and(Vec::is_empty) => {
            json!({ "connected": true, "logins": logins, "next": NO_LOGIN_FOR_SITE })
        }
        (None, Some(logins)) => json!({ "connected": true, "logins": logins }),
    };
    text_result(&answer)
}

impl AttentionRegistry {
    /// `listVaultItems(params)`.
    pub fn list_vault_items(
        &mut self,
        ports: &mut dyn AttentionPorts,
        params: &Value,
    ) -> Result<Value, AttentionFailure> {
        parse_call(
            ports,
            "list_vault_items",
            &params["arguments"],
            "Invalid Vault list request.",
        )?;
        let agent_id = owner_agent(params);
        if self.options.has_vault_items && !ports.vault_ready() {
            let status = ports.vault_status();
            return Ok(browser_takeover_error(Some(&format!(
                "{} Or use request_takeover.",
                vault_closed_text(Some(&status))
            ))));
        }
        let listed = match (&agent_id, self.options.has_vault_items) {
            (Some(agent_id), true) => ports.vault_list_for_agent(agent_id).map(Some),
            _ => Ok(None),
        };
        let answer = match listed {
            Err(_) => {
                return Ok(browser_takeover_error(Some(
                    "The Vault could not be read. Ask the user, or use request_takeover.",
                )));
            }
            Ok(None) => json!({
                "available": false,
                "logins": [],
                "cards": [],
                "contacts": [],
                "next": "No Vault is available. Ask the user, or use request_takeover.",
            }),
            Ok(Some(listed)) => {
                let mut answer = Map::new();
                answer.insert("available".into(), json!(true));
                if let Some(map) = listed.as_object() {
                    for (key, value) in map {
                        answer.insert(key.clone(), value.clone());
                    }
                }
                Value::Object(answer)
            }
        };
        Ok(text_result(&answer))
    }

    /// `saveVaultItem(params, requestedByPerson)`.
    pub fn save_vault_item(
        &mut self,
        ports: &mut dyn AttentionPorts,
        params: &Value,
        requested_by_person: &mut dyn FnMut() -> bool,
    ) -> Result<Value, AttentionFailure> {
        let arguments = &params["arguments"];
        if let Some(password) = arguments.get("password").and_then(Value::as_str) {
            ports.register_secret_value(password);
        }
        if let Some(key) = arguments
            .get("twoStepKey")
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty())
        {
            ports.register_secret_value(key);
            if let Some(secret) = ports.two_step_key_secret(key).filter(|s| !s.is_empty()) {
                ports.register_secret_value(&secret);
            }
        }
        let args = parse_call(
            ports,
            "save_vault_item",
            arguments,
            "Invalid Vault save request.",
        )?;
        let thread_id = str_of(params, "threadId").to_string();
        if args.get("password").is_some() {
            if ports.messaging_thread(&thread_id) {
                return Ok(browser_takeover_error(Some(
                    VAULT_PASSWORD_EXTERNAL_REFUSED,
                )));
            }
            if !requested_by_person() {
                return Ok(browser_takeover_error(Some(VAULT_PASSWORD_PERSON_ONLY)));
            }
        }
        if args.get("twoStepKey").is_some() && !requested_by_person() {
            return Ok(browser_takeover_error(Some(VAULT_PASSWORD_PERSON_ONLY)));
        }
        let (true, Some(agent_id)) = (self.options.has_vault_items, owner_agent(params)) else {
            return Ok(browser_takeover_error(Some(VAULT_UNAVAILABLE)));
        };
        if !ports.vault_ready() {
            let status = ports.vault_status();
            return Ok(browser_takeover_error(Some(vault_closed_text(Some(
                &status,
            )))));
        }
        let change = match vault_change(&args, &mut |key| ports.two_step_key_valid(key)) {
            Ok(change) => change,
            Err(text) => return Ok(browser_takeover_error(Some(&text))),
        };
        let agent = vault_agent(ports, &agent_id);
        let new_login = str_of(&change, "kind") == "newLogin";
        let saved = if new_login {
            ports.vault_save_login(&change["login"], &agent)
        } else {
            ports.vault_save(&change, &agent)
        };
        let saved = match saved {
            Ok(saved) => saved,
            Err(failure) => return Ok(vault_failure("save", &failure)),
        };
        let mut key_saved = false;
        if new_login && let Some(key) = change.get("twoStepKey") {
            let keyed = ports.vault_save(
                &json!({ "kind": "login", "id": saved.get("id").cloned().unwrap_or(Value::Null), "twoStepKey": key }),
                &agent,
            );
            if let Err(failure) = keyed {
                return Ok(vault_failure("save", &failure));
            }
            key_saved = true;
        }
        let mut item = Map::new();
        for key in ["id", "kind", "name"] {
            if let Some(value) = saved.get(key) {
                item.insert(key.into(), value.clone());
            }
        }
        let item = Value::Object(item);
        if saved.get("changed").is_some() && !truthy(saved.get("changed")) && !key_saved {
            return Ok(vault_result("unchanged", &item));
        }
        let created = truthy(saved.get("created"));
        let text = text_with(
            if created {
                "status.agent.vaultAdded"
            } else {
                "status.agent.vaultUpdated"
            },
            &[(
                "name",
                &super::registry::id_text(item.get("name").unwrap_or(&Value::Null)),
            )],
        );
        ports.note_vault_change(&agent_id, &thread_id, str_of(params, "turnId"), &text);
        Ok(vault_result(
            if created { "added" } else { "updated" },
            &item,
        ))
    }

    /// `requestVaultItem(client, request, params)`: `None` when the form is shown (the answer comes later).
    pub fn request_vault_item(
        &mut self,
        ports: &mut dyn AttentionPorts,
        client: &str,
        request: &Value,
        params: &Value,
    ) -> Result<Option<Value>, AttentionFailure> {
        let args = parse_call(
            ports,
            "request_vault_item",
            &params["arguments"],
            "Invalid Vault request.",
        )?;
        let ready = self.options.has_vault_items && ports.vault_ready();
        if !ready {
            let status = self.options.has_vault_items.then(|| ports.vault_status());
            return Ok(Some(browser_takeover_error(Some(vault_closed_text(
                status.as_deref(),
            )))));
        }
        if ports.messaging_thread(str_of(params, "threadId")) {
            return Ok(Some(browser_takeover_error(Some(
                "request_vault_item does not work in a Slack, Discord or Telegram chat. Ask the user to add the item in Server settings > Vault.",
            ))));
        }
        let spec = match vault_request_form_spec(&args) {
            Ok(spec) => spec,
            Err(text) => return Ok(Some(browser_takeover_error(Some(&text)))),
        };
        let block = SurfacedUiBlock {
            block_id: ports.new_handle(),
            spec,
            api_key: None,
            vault_kind: Some(str_of(&args, "kind").to_string()),
            location: false,
        };
        self.surface_ui_block(ports, client, request, block, None)
            .map_err(ApprovalFailure::Defect)?;
        Ok(None)
    }

    /// The first half of an agent's Vault delete: finds the item and asks the owner. Nothing is deleted here. The card
    /// names the item (kind, title, site) and never shows a secret. The approval is `owner_only`, which also makes it
    /// `always_ask`: the auto-approve settings of the agent and "approve all" never answer it.
    /// Give an accepted decision to [`Self::delete_vault_item_approved`]; with any other decision nothing is deleted.
    /// `aborted` is `request.signal?.aborted`.
    pub fn delete_vault_item_start(
        &mut self,
        ports: &mut dyn AttentionPorts,
        client: &str,
        request: &Value,
        aborted: bool,
        params: &Value,
    ) -> Result<DeleteStart, AttentionFailure> {
        let args = parse_call(
            ports,
            "delete_vault_item",
            &params["arguments"],
            "Invalid Vault delete request.",
        )?;
        let (true, Some(agent_id)) = (self.options.has_vault_items, owner_agent(params)) else {
            return Ok(DeleteStart::Done(browser_takeover_error(Some(VAULT_UNAVAILABLE))));
        };
        if !ports.vault_ready() {
            let status = ports.vault_status();
            return Ok(DeleteStart::Done(browser_takeover_error(Some(vault_closed_text(Some(&status))))));
        }
        let listed = ports
            .vault_list_for_agent(&agent_id)
            .map_err(ApprovalFailure::Defect)?;
        let id = str_of(&args, "id");
        let found = [("login", "logins"), ("card", "cards"), ("contact", "contacts")]
            .into_iter()
            .find_map(|(kind, list)| {
                listed[list]
                    .as_array()?
                    .iter()
                    .find(|item| item.get("id").and_then(Value::as_str) == Some(id))
                    .map(|item| (kind, item.clone()))
            });
        let Some((kind, item)) = found else {
            return Ok(DeleteStart::Done(browser_takeover_error(Some(
                "No Vault item has this id. Call list_vault_items.",
            ))));
        };
        let approval = json!({
            "requestId": request["id"],
            "agentId": agent_id,
            "threadId": params.get("threadId").cloned().unwrap_or(Value::Null),
            "turnId": params.get("turnId").cloned().unwrap_or(Value::Null),
            "kind": "permissions",
            "command": null,
            "cwd": null,
            "reason": delete_reason(kind, &item),
            "grantRoot": null,
            "permissions": null,
        });
        let options = AwaitOptions {
            owner_only: true,
            ..AwaitOptions::default()
        };
        let answer = self.await_tool_answer(ports, client, request, aborted, &approval, options);
        self.run_finalizers(ports);
        Ok(match answer {
            ToolAnswer::Decided(decision) => DeleteStart::Decided(decision.decision),
            ToolAnswer::Waiting => DeleteStart::Waiting,
        })
    }

    /// The second half of an agent's Vault delete, after the owner accepted ([`Self::delete_vault_item_start`]).
    /// Never call it without that approval.
    pub fn delete_vault_item_approved(
        &mut self,
        ports: &mut dyn AttentionPorts,
        params: &Value,
    ) -> Result<Value, AttentionFailure> {
        self.delete_vault_item(ports, params)
    }

    /// `deleteVaultItem(params)`: deletes at once. Only [`Self::delete_vault_item_approved`] calls it.
    fn delete_vault_item(
        &mut self,
        ports: &mut dyn AttentionPorts,
        params: &Value,
    ) -> Result<Value, AttentionFailure> {
        let args = parse_call(
            ports,
            "delete_vault_item",
            &params["arguments"],
            "Invalid Vault delete request.",
        )?;
        let (true, Some(agent_id)) = (self.options.has_vault_items, owner_agent(params)) else {
            return Ok(browser_takeover_error(Some(VAULT_UNAVAILABLE)));
        };
        if !ports.vault_ready() {
            let status = ports.vault_status();
            return Ok(browser_takeover_error(Some(vault_closed_text(Some(
                &status,
            )))));
        }
        let deleted = match ports.vault_delete(str_of(&args, "id"), &agent_id) {
            Ok(deleted) => deleted,
            Err(failure) => return Ok(vault_failure("delete", &failure)),
        };
        let Some(deleted) = deleted else {
            return Ok(browser_takeover_error(Some(
                "No Vault item has this id. Call list_vault_items.",
            )));
        };
        let name = super::registry::id_text(deleted.get("name").unwrap_or(&Value::Null));
        ports.note_vault_change(
            &agent_id,
            str_of(params, "threadId"),
            str_of(params, "turnId"),
            &text_with("status.agent.vaultDeleted", &[("name", &name)]),
        );
        Ok(vault_result("deleted", &deleted))
    }

    /// `listVaultLogins(params)`: the logins of the password manager for the page of a tab.
    pub fn list_vault_logins(
        &mut self,
        ports: &mut dyn AttentionPorts,
        params: &Value,
    ) -> Result<Value, AttentionFailure> {
        match self.login_list_page(ports, params)? {
            LoginList::Answer(answer) => Ok(answer),
            LoginList::Page { origin, agent_id } => Ok(login_list_answer(
                ports.logins_for(&origin, agent_id.as_deref()),
            )),
        }
    }

    pub fn login_list_page(
        &mut self,
        ports: &mut dyn AttentionPorts,
        params: &Value,
    ) -> Result<LoginList, AttentionFailure> {
        let args = parse_call(
            ports,
            "list_logins",
            &params["arguments"],
            "Invalid login list request.",
        )?;
        let tab_id = args.get("tabId").cloned().unwrap_or(Value::Null);
        let tabs = ports.list_tabs();
        let tab = tabs.into_iter().find(|t| t.get("id") == Some(&tab_id));
        let usable = match &tab {
            Some(tab) if tab.get("ownerAgentId") == params.get("ownerAgentId") => {
                ports.tool_can_use_tab(params, &super::registry::id_text(&tab_id))
            }
            _ => false,
        };
        let Some(tab) = tab.filter(|_| usable) else {
            return Ok(LoginList::Answer(browser_takeover_error(Some(
                &crate::attention_prompts::text("error.backend.browserTabNotFound"),
            ))));
        };
        if !self.options.has_password_vault {
            return Ok(LoginList::Answer(login_list_answer(Ok(None))));
        }
        Ok(LoginList::Page {
            origin: str_of(&tab, "url").to_string(),
            agent_id: get_string(&tab, "ownerAgentId").map(str::to_string),
        })
    }

    /// The first half of `cardVault(client, request, params).approve(cardId, page, frames)`: finds the card and asks the
    /// owner. `aborted` is `request.signal?.aborted`.
    #[allow(clippy::too_many_arguments)]
    pub fn card_fill_approve_start(
        &mut self,
        ports: &mut dyn AttentionPorts,
        client: &str,
        request: &Value,
        aborted: bool,
        params: &Value,
        card_id: &str,
        page: &str,
        frames: &[String],
    ) -> Result<CardFillStart, AttentionFailure> {
        let (true, Some(agent_id)) = (self.options.has_vault_items, owner_agent(params)) else {
            return Ok(CardFillStart::NoVault);
        };
        let listed = ports
            .vault_list_for_agent(&agent_id)
            .map_err(ApprovalFailure::Defect)?;
        let card = listed["cards"]
            .as_array()
            .and_then(|cards| cards.iter().find(|c| c.get("id") == Some(&json!(card_id))))
            .cloned();
        let Some(card) = card else {
            return Ok(CardFillStart::Refused);
        };
        let others: Vec<&str> = frames
            .iter()
            .map(String::as_str)
            .filter(|f| *f != page)
            .collect();
        let label = match get_string(&card, "label").filter(|l| !l.is_empty()) {
            Some(label) => label.to_string(),
            None => format!(
                "•••• {}",
                super::registry::id_text(card.get("last4").unwrap_or(&Value::Null))
            ),
        };
        let mut reason = text_with(
            "status.agent.vaultCardFill",
            &[("card", &label), ("site", page)],
        );
        if !others.is_empty() {
            reason.push(' ');
            reason.push_str(&text_with(
                "status.agent.vaultCardFillFrames",
                &[("origins", &others.join(", "))],
            ));
        }
        let approval = json!({
            "requestId": request["id"],
            "agentId": agent_id,
            "threadId": params.get("threadId").cloned().unwrap_or(Value::Null),
            "turnId": params.get("turnId").cloned().unwrap_or(Value::Null),
            "kind": "permissions",
            "command": null,
            "cwd": null,
            "reason": reason,
            "grantRoot": null,
            "permissions": null,
        });
        let options = AwaitOptions {
            owner_only: true,
            ..AwaitOptions::default()
        };
        let answer = self.await_tool_answer(ports, client, request, aborted, &approval, options);
        self.run_finalizers(ports);
        Ok(match answer {
            ToolAnswer::Decided(decision) => CardFillStart::Decided(decision.decision),
            ToolAnswer::Waiting => CardFillStart::Waiting,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brands_and_schemes() {
        assert_eq!(card_brand("4111"), Some("visa"));
        assert_eq!(card_brand("2720"), Some("mastercard"));
        assert_eq!(card_brand("2721"), None);
        assert_eq!(card_brand("2221"), Some("mastercard"));
        assert_eq!(card_brand("5599"), Some("mastercard"));
        assert_eq!(card_brand("3712"), Some("amex"));
        assert_eq!(card_brand("6449"), Some("discover"));
        assert_eq!(card_brand("6011"), Some("discover"));
        assert_eq!(card_brand("6012"), None);
        assert!(has_scheme("HTTP://x"));
        assert!(!has_scheme("x.com"));
        assert_eq!(
            website_url(" example.com ")
                .unwrap()
                .origin()
                .ascii_serialization(),
            "https://example.com"
        );
        assert_eq!(entered_expiry(" 4 / 27 "), (json!(4), json!(2027)));
        assert_eq!(entered_expiry("4/2027"), (json!(4), json!(2027)));
        assert_eq!(entered_expiry("4/202"), (Value::Null, Value::Null));
    }
}
