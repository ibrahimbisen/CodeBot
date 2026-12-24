//! Secure authentication of the agents' tabs (`BrowserHost.prepareSecret` and the hosted-page route
//! `prepareHostedSecret` of `src/backend/browser-rust-pages.ts`). The agent names the fields; the app types the secret
//! into them. The secret goes only in the arguments of host calls: never in a snapshot, a log or an error text.
//!
//! Not here: the hidden password field of a split sign-in form (such a form is not "fillable": the person types), and
//! the wait for the next page that the TS does with its window events (a poll of the address instead).
use super::text::{AppError, AppResult};
use super::{BrowserApp, lock};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// `SECRET_FINGERPRINT_FIELDS`: the fields that must not change between the target check and the write.
const FINGERPRINT: &str = r#"function() { return JSON.stringify([this.localName, this.type, this.id, this.name, this.getAttribute('autocomplete'), this.getAttribute('aria-label'), this.form?.action, this.form?.method, [...(this.form?.elements ?? [])].some((element) => element.hasAttribute('formmethod') && element.getAttribute('formmethod').trim().toLowerCase() !== 'post')]); }"#;

/// `SECRET_TARGET_FUNCTION`: the origin of the page when the node is a live field of it, else false.
const TARGET: &str = r#"function(input) { return this.isConnected && this.ownerDocument === document && (location.protocol === 'https:' || location.protocol === 'http:') && (!input || (this.localName === 'input' && !this.disabled && !this.readOnly && ['password','text','tel','number'].includes(this.type))) ? location.origin : false; }"#;

/// `SECRET_KIND_FUNCTION`: what the field is for (a password, a one-time code, a hidden password).
const KIND: &str = r#"function() {
  const words = (text) => text.replace(/([a-z])([A-Z0-9])/g, '$1 $2').toLowerCase().replace(/[^a-z0-9]+/g, ' ');
  const labelledBy = (this.getAttribute('aria-labelledby') ?? '').split(/\s+/).map((id) => (id && this.getRootNode().getElementById?.(id)?.textContent) || '');
  const named = words([this.id, this.name, this.getAttribute('aria-label') ?? '', this.getAttribute('placeholder') ?? '', this.title, ...[...(this.labels ?? [])].map((label) => label.textContent ?? ''), ...labelledBy].join(' '));
  const codeWord = /totp|\b(?:otp|2fa|mfa)+(?:code|token|pin)?\b|\bauthenticator\b|\bauthentication ?(?:app|code)\b|\bone ?time ?(?:code|password|passcode|pin)\b|\bverification ?code\b|\btwo ?(?:factor|step)\b|\bmulti ?factor\b/;
  const authenticatorForm = () => { const text = words(this.form?.innerText ?? ''); return /\bauthenticator\b|\bauthentication ?app\b|\btotp\b/.test(text) && !/\be ?mail(?:ed)?\b|\bsms\b|\btext (?:message|messaged)\b|\btexted\b/.test(text); };
  const oneTimeCode = (this.getAttribute('autocomplete') ?? '').toLowerCase().split(/\s+/).includes('one-time-code') || (['text', 'tel', 'number'].includes(this.type) && (codeWord.test(named) || (/\b(?:pass)?code\b/.test(named) && authenticatorForm())) && !/backup|recovery|mail|phone|sms|name|label|promo|coupon|voucher|discount|gift|invite|referral|zip|postal|country|card|cvc|cvv|csc/.test(named));
  const shown = (element) => element.checkVisibility({ visibilityProperty: true });
  const formInputs = [...(this.form?.elements ?? [])].filter((element) => element.localName === 'input' && element !== this);
  const hiddenPassword = this.type === 'password' && !shown(this) && formInputs.some((element) => ['text', 'email', 'tel'].includes(element.type) && !element.disabled && !element.readOnly && shown(element)) && !formInputs.some((element) => element.type === 'password' && shown(element));
  return { password: this.type === 'password' || (this.type === 'text' && !['', 'none'].includes(getComputedStyle(this).getPropertyValue('-webkit-text-security'))), oneTimeCode, hiddenPassword };
}"#;

/// `SECRET_ENTER_VALID_FUNCTION`.
const ENTER_VALID: &str = r#"function(origin, input) { return this.isConnected && this.ownerDocument === document && location.origin === origin && (!input || (!this.disabled && !this.readOnly)); }"#;

/// `SECRET_SELECT_FUNCTION`.
const SELECT: &str = r#"function(origin) {
  if (!this.isConnected || this.ownerDocument !== document || location.origin !== origin || this.disabled || this.readOnly) throw new Error('Authentication target changed.');
  this.select();
}"#;

/// `SECRET_BUTTON_READY_FUNCTION`.
const BUTTON_READY: &str = r#"function(origin, expected) {
  return new Promise((resolve, reject) => {
    const finish = (error) => { observer.disconnect(); clearTimeout(timer); error ? reject(new Error(error)) : resolve(); };
    const check = () => {
      if (!this.isConnected || this.ownerDocument !== document || location.origin !== origin || JSON.stringify([this.localName, this.type, this.id, this.name, this.getAttribute('autocomplete'), this.getAttribute('aria-label'), this.form?.action, this.form?.method, [...(this.form?.elements ?? [])].some((element) => element.hasAttribute('formmethod') && element.getAttribute('formmethod').trim().toLowerCase() !== 'post')]) !== expected) return finish('Authentication target changed.');
      if (!this.disabled && this.getAttribute('aria-disabled') !== 'true') finish();
    };
    const observer = new MutationObserver(check);
    const timer = setTimeout(() => finish('Authentication submit button is not ready.'), 2000);
    observer.observe(this, { attributes: true });
    observer.observe(this.getRootNode(), { childList: true, subtree: true });
    check();
  });
}"#;

/// The wipe of a field after the submit.
const WIPE: &str = "function() { this.value = ''; this.defaultValue = ''; return this.value === ''; }";

/// `SECRET_SCAN_FUNCTION`: true when the secret is still in the page.
const SCAN: &str = r#"function(secret) {
  const found = (value) => typeof value === 'string' && value.includes(secret);
  if (found(document.title) || found(location.href)) return true;
  const walk = (root) => {
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT);
    for (let node = walker.currentNode; node; node = walker.nextNode()) {
      if (node.nodeType === Node.TEXT_NODE) {
        if (found(node.data)) return true;
        continue;
      }
      if (node.nodeType !== Node.ELEMENT_NODE) continue;
      if ('value' in node && found(String(node.value))) return true;
      for (const attribute of node.attributes) if (found(attribute.value)) return true;
      if (node.shadowRoot && walk(node.shadowRoot)) return true;
    }
    return false;
  };
  return walk(document);
}"#;

/// A prepared secure input of one tab.
pub(super) struct SecretEntry {
    tab_id: String,
    origin: String,
    url: String,
    documents: u64,
    inputs: Vec<Value>,
    button: Option<Value>,
    fingerprints: Vec<String>,
    submission: String,
    method: String,
    confirmation: bool,
    with_code: bool,
    code_fields: usize,
    digits: u64,
}

/// The answer of `prepare_agent_secret` (`PreparedBrowserSecret`).
pub struct PreparedAgentSecret {
    pub handle: String,
    pub method: String,
    pub origin: String,
    pub digits: u64,
    /// Agent code (`evaluate`, `run_script`) ran in this page: the shared fill is refused.
    pub agent_scripted_origin: bool,
    pub vault_fillable: bool,
    pub with_code: bool,
}

pub(super) type Secrets = std::sync::Mutex<HashMap<String, SecretEntry>>;

static HANDLES: AtomicU64 = AtomicU64::new(1);

/// The origin of an address (`new URL(url).origin`), when it is a web address.
pub(super) fn web_origin(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    matches!(parsed.scheme(), "http" | "https").then(|| parsed.origin().ascii_serialization())
}

fn failed(why: &str) -> AppError {
    AppError::new(format!("Secure authentication is unavailable. {why} Correct the request, or use browser takeover."))
}

fn target_list(args: &Value) -> Vec<Value> {
    args.get("targets").and_then(Value::as_array).cloned().unwrap_or_default()
}

impl BrowserApp {
    async fn secret_call(&self, host_id: &str, target: &Value, declaration: &str, args: Vec<Value>) -> AppResult<Value> {
        let params = json!({ "tabId": host_id, "target": target, "function": declaration, "args": args, "frameWorld": true });
        Ok(self.host_call("nodeCall", params).await?["value"].clone())
    }

    /// `prepareSecret(params)`: checks the tab and the field targets, and keeps them for `submit_agent_secret`.
    pub async fn prepare_agent_secret(&self, thread_id: &str, owner_agent_id: Option<&str>, args: &Value) -> AppResult<PreparedAgentSecret> {
        let tab_id = args.get("tabId").and_then(Value::as_str).ok_or_else(|| AppError::new("tabId is required."))?.to_string();
        {
            let s = lock(&self.state);
            let usable = s.tab(&tab_id).is_some_and(|tab| Self::tab_usable(tab, thread_id, owner_agent_id));
            if !usable {
                return Err(AppError::new(format!("Unknown browser tab: {tab_id}")));
            }
            if s.user_control.contains_key(&tab_id) {
                return Err(AppError::new(format!("A person controls the browser tab {tab_id} now.")));
            }
        }
        if lock(&self.secrets).values().any(|entry| entry.tab_id == tab_id) {
            return Err(AppError::new("Authentication is already active."));
        }
        let method = args.get("method").and_then(Value::as_str).unwrap_or("password").to_string();
        let digits = args.get("digits").and_then(Value::as_u64).unwrap_or(6);
        let submission = args.get("submission").and_then(Value::as_str).unwrap_or("enter").to_string();
        let targets = target_list(args);
        let submit_target = args.get("submitTarget").filter(|target| !target.is_null()).cloned();
        let login = args.get("loginId").and_then(Value::as_str).is_some_and(|login| !login.is_empty());
        let digit_fields = method == "password" && targets.len() > 2;
        if (method != "password" || digit_fields) && digits < 4 {
            return Err(AppError::new("Authentication codes require 4\u{2013}12 digits."));
        }
        let count_wrong = if method == "password" {
            digit_fields && (!login || targets.len() as u64 != digits + 1)
        } else {
            targets.len() != 1 && targets.len() as u64 != digits
        };
        if count_wrong || (submission == "click") != submit_target.is_some() {
            return Err(AppError::new(if submission == "click" && submit_target.is_none() {
                "Invalid authentication targets: submission=click needs submitTarget.".to_string()
            } else if submission != "click" && submit_target.is_some() {
                "Invalid authentication targets: submitTarget is only for submission=click.".to_string()
            } else if method == "password" {
                format!("Invalid authentication targets: method=password needs one field target, a password and its confirmation field, or, with loginId, the password field and then one code field or {digits} digit field targets.")
            } else {
                format!("Invalid authentication targets: use one field target for the whole code, or {digits} digit field targets.")
            }));
        }
        let (host_id, documents) = {
            let s = lock(&self.state);
            let tab = s.tab(&tab_id).ok_or_else(|| AppError::text("error.backend.browserTabNotFound", &[]))?;
            (tab.host_id.clone(), tab.documents)
        };
        let Some(host_id) = host_id else { return Err(failed("The tab has no page.")) };
        let url = self.host_call("url", json!({ "tabId": host_id })).await?["url"].as_str().unwrap_or_default().to_string();
        let Some(page_origin) = web_origin(&url) else { return Err(AppError::new("Secure authentication requires HTTP or HTTPS.")) };
        let mut all: Vec<Value> = targets.clone();
        all.extend(submit_target.clone());
        let mut origin = String::new();
        let mut fingerprints = Vec::new();
        let mut kinds: Vec<Value> = Vec::new();
        for (index, target) in all.iter().enumerate() {
            let input = index < targets.len();
            let label = if input { if targets.len() == 1 { "The field target".to_string() } else { format!("Field target {}", index + 1) } } else { "submitTarget".to_string() };
            let valid = self.secret_call(&host_id, target, TARGET, vec![json!(input)]).await.map_err(|e| failed(&format!("{label}: {}", e.message)))?;
            let Some(valid) = valid.as_str().map(str::to_string) else {
                return Err(failed(&if input {
                    format!("{label} is not an enabled, editable password, text, tel, or number input of this page. Target the input itself, not its label or container.")
                } else {
                    format!("{label} is not on this page. Take a fresh snapshot and target the page's submit button.")
                }));
            };
            if !origin.is_empty() && origin != valid {
                return Err(failed(&format!("{label} is in another frame than the first field target. Target one form.")));
            }
            origin = valid;
            let print = self.secret_call(&host_id, target, FINGERPRINT, vec![]).await.ok().and_then(|v| v.as_str().map(str::to_string));
            let Some(print) = print else { return Err(failed(&format!("{label} is no longer available. Take a fresh snapshot."))) };
            fingerprints.push(print);
            if input {
                kinds.push(self.secret_call(&host_id, target, KIND, vec![]).await.unwrap_or(Value::Null));
            }
        }
        if origin != page_origin {
            return Err(failed("The field target is in a frame of another site. Use browser takeover for this form."));
        }
        let flag = |kind: &Value, key: &str| kind.get(key) == Some(&json!(true));
        let confirmation = method == "password" && targets.len() == 2 && kinds.get(1).is_some_and(|kind| flag(kind, "password"));
        let with_code = method == "password" && targets.len() > 1 && !confirmation;
        if confirmation && !kinds.first().is_some_and(|kind| flag(kind, "password")) {
            return Err(failed("A password and its confirmation must both be password fields."));
        }
        if with_code && !login {
            return Err(failed("A password and its confirmation must both be password fields. A form that also asks for the authenticator code needs loginId."));
        }
        let code_fields = if method == "password" { targets.len().saturating_sub(1) } else { targets.len() };
        let vault_fillable = kinds.iter().enumerate().all(|(index, kind)| {
            if flag(kind, "hiddenPassword") {
                return false;
            }
            if method == "password" && (index == 0 || confirmation) { flag(kind, "password") } else { (method != "password" || with_code) && flag(kind, "oneTimeCode") }
        });
        let agent_scripted = lock(&self.state).tab(&tab_id).is_some_and(|tab| tab.agent_code.as_ref().is_some_and(|(code_origin, doc)| *code_origin == origin && *doc == documents));
        let handle = format!("secret-{}", HANDLES.fetch_add(1, Ordering::Relaxed));
        let entry = SecretEntry {
            tab_id,
            origin: origin.clone(),
            url,
            documents,
            inputs: targets,
            button: submit_target,
            fingerprints,
            submission,
            method: method.clone(),
            confirmation,
            with_code,
            code_fields,
            digits,
        };
        lock(&self.secrets).insert(handle.clone(), entry);
        Ok(PreparedAgentSecret {
            handle,
            method,
            origin,
            digits: if with_code { 6 } else { digits },
            agent_scripted_origin: agent_scripted,
            vault_fillable,
            with_code,
        })
    }

    /// `secret.cancel()`.
    pub fn cancel_agent_secret(&self, handle: &str) {
        lock(&self.secrets).remove(handle);
    }

    /// `secret.submit(secret, vault, code)`: `"submitted"`, or `"takeover"` when the person must look at the page.
    pub async fn submit_agent_secret(&self, handle: &str, secret: &str, vault: bool, code: Option<&str>) -> Result<&'static str, String> {
        let entry = lock(&self.secrets).remove(handle).ok_or_else(|| "Authentication request expired.".to_string())?;
        // The reason that the agent may read: a known step of the secure input, never the secret or the page text.
        const REASONS: [&str; 6] = [
            "Authentication page changed.",
            "Authentication target changed.",
            "Authentication submit button is not ready.",
            "Authentication field did not keep the value.",
            "Authentication submission timed out.",
            "Authentication page reload timed out.",
        ];
        self.enter_secret(&entry, secret, vault, code).await.map_err(|error| {
            REASONS.iter().find(|reason| error.message.contains(**reason)).map(|reason| (*reason).to_string()).unwrap_or_default()
        })
    }

    async fn enter_secret(&self, entry: &SecretEntry, secret: &str, vault: bool, code: Option<&str>) -> AppResult<&'static str> {
        let (host_id, documents) = {
            let s = lock(&self.state);
            let tab = s.tab(&entry.tab_id).ok_or_else(|| AppError::new("Authentication request expired."))?;
            (tab.host_id.clone(), tab.documents)
        };
        let Some(host_id) = host_id else { return Err(AppError::new("Authentication request expired.")) };
        if documents != entry.documents {
            return Err(AppError::new("Authentication request expired."));
        }
        let length = if vault && entry.code_fields == 1 { "4,12".to_string() } else { entry.digits.to_string() };
        let digit_ok = |text: &str| {
            let (low, high) = length.split_once(',').map_or((entry.digits as usize, entry.digits as usize), |(a, b)| (a.parse().unwrap_or(4), b.parse().unwrap_or(12)));
            (low..=high).contains(&text.chars().count()) && text.chars().all(|c| c.is_ascii_digit())
        };
        if (entry.method != "password" && !digit_ok(secret)) || (entry.with_code && (!vault || code.is_none_or(|c| !digit_ok(c)))) {
            return Err(AppError::new("Enter the requested number of digits."));
        }
        let spread = |value: &str, fields: usize| -> Vec<String> { if fields == 1 { vec![value.to_string()] } else { value.chars().map(String::from).collect() } };
        let values: Vec<String> = if entry.method != "password" {
            spread(secret, entry.code_fields)
        } else if entry.confirmation {
            vec![secret.to_string(), secret.to_string()]
        } else {
            let mut values = vec![secret.to_string()];
            if let Some(code) = code.filter(|_| entry.with_code) {
                values.extend(spread(code, entry.code_fields));
            }
            values
        };
        let mut secrets = vec![secret.to_string()];
        secrets.extend(code.filter(|_| entry.with_code).map(str::to_string));
        let queue = lock(&self.state).tab(&entry.tab_id).map(|tab| tab.queue.clone()).ok_or_else(|| AppError::new("Authentication request expired."))?;
        let _held = queue.lock().await;
        if vault {
            self.host_call("secretGuardStart", json!({ "tabId": host_id, "secrets": secrets })).await?;
        }
        let entered = tokio::time::timeout(Duration::from_secs(10), self.type_secret(entry, &host_id, &values)).await;
        let entered = match entered {
            Ok(entered) => entered,
            Err(_) => Err(AppError::new("Authentication submission timed out.")),
        };
        let mut leaked = false;
        let mut cleared = false;
        let sent = match entered {
            Ok(done) => done,
            Err(error) => {
                if vault {
                    let _ = self.host_call("secretGuardEnd", json!({ "tabId": host_id })).await;
                }
                let _ = self.wipe_secret(entry, &host_id, &secrets).await;
                return Err(error);
            }
        };
        if sent && entry.submission != "on_input" {
            // The next page: poll the address for a change, as the TS waits for the navigation (5 s).
            for _ in 0..20 {
                tokio::time::sleep(Duration::from_millis(250)).await;
                let now = self.host_call("url", json!({ "tabId": host_id })).await.ok().and_then(|v| v["url"].as_str().map(str::to_string));
                if now.as_deref() != Some(entry.url.as_str()) {
                    break;
                }
            }
        }
        if vault {
            leaked = self.host_call("secretGuardEnd", json!({ "tabId": host_id })).await.map(|v| v["leaked"] == json!(true)).unwrap_or(false);
        }
        let still_here = self.host_call("url", json!({ "tabId": host_id })).await.ok().and_then(|v| v["url"].as_str().map(str::to_string)).as_deref() == Some(entry.url.as_str());
        if still_here {
            cleared = self.wipe_secret(entry, &host_id, &secrets).await;
        }
        let kept = !still_here || cleared;
        if kept {
            for value in &secrets {
                let _ = self.host_call("documentSecret", json!({ "tabId": host_id, "secret": value, "shown": still_here && !cleared })).await;
            }
        } else {
            drop(_held);
            let _ = self.reload(&entry.tab_id).await;
        }
        self.refresh_info(&entry.tab_id, &host_id).await;
        Ok(if !leaked && kept { "submitted" } else { "takeover" })
    }

    /// The page steps of `enter`: the fields are re-checked, then written, then the form goes.
    async fn type_secret(&self, entry: &SecretEntry, host_id: &str, values: &[String]) -> AppResult<bool> {
        let changed = || AppError::new("Authentication target changed.");
        let sequence: Vec<&Value> = entry.inputs.iter().chain(entry.button.iter()).collect();
        for (index, node) in sequence.iter().enumerate() {
            let print = self.secret_call(host_id, node, FINGERPRINT, vec![]).await?;
            if print.as_str() != entry.fingerprints.get(index).map(String::as_str) {
                return Err(changed());
            }
            let valid = self.secret_call(host_id, node, ENTER_VALID, vec![json!(entry.origin), json!(index < entry.inputs.len())]).await?;
            if valid != json!(true) {
                return Err(changed());
            }
        }
        for (index, node) in entry.inputs.iter().enumerate() {
            let text = values.get(index).ok_or_else(changed)?;
            let params = json!({ "tabId": host_id, "target": node, "function": SELECT, "args": [entry.origin], "frameWorld": true, "focus": true, "insertText": text });
            self.host_call("nodeCall", params).await?;
            if self.page_url(host_id).await.as_deref() != Some(entry.url.as_str()) {
                return Err(AppError::new("Authentication page changed."));
            }
        }
        if entry.submission == "on_input" {
            return Ok(false);
        }
        if entry.submission == "click" {
            if let Some(button) = &entry.button {
                let expected = entry.fingerprints.last().cloned().map_or(Value::Null, Value::from);
                self.secret_call(host_id, button, BUTTON_READY, vec![json!(entry.origin), expected]).await?;
                self.host_call("click", json!({ "tabId": host_id, "target": button })).await?;
                return Ok(true);
            }
        } else if entry.submission == "enter" {
            let last = entry.inputs.last().ok_or_else(changed)?;
            let print = self.secret_call(host_id, last, FINGERPRINT, vec![]).await?;
            if print.as_str() != entry.fingerprints.get(entry.inputs.len() - 1).map(String::as_str) {
                return Err(changed());
            }
            let params = json!({ "tabId": host_id, "target": last, "function": "function() { return true; }", "args": [], "frameWorld": true, "focus": true });
            self.host_call("nodeCall", params).await?;
            self.host_call("press", json!({ "tabId": host_id, "key": "Enter" })).await?;
            return Ok(true);
        }
        Ok(false)
    }

    async fn page_url(&self, host_id: &str) -> Option<String> {
        self.host_call("url", json!({ "tabId": host_id })).await.ok().and_then(|v| v["url"].as_str().map(str::to_string))
    }

    /// `clear(secrets)`: the fields are emptied and the page holds no copy of the secret.
    async fn wipe_secret(&self, entry: &SecretEntry, host_id: &str, secrets: &[String]) -> bool {
        for node in &entry.inputs {
            if self.secret_call(host_id, node, WIPE, vec![]).await.ok() != Some(json!(true)) {
                return false;
            }
        }
        for value in secrets {
            let scan = self.host_call("automationCall", json!({ "tabId": host_id, "function": SCAN, "args": [value] })).await;
            if scan.map(|v| v["value"].clone()).ok() != Some(json!(false)) {
                return false;
            }
        }
        true
    }
}
