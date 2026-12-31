//! Secure authentication of the agents' tabs (`BrowserHost.prepareSecret` and the hosted-page route
//! `prepareHostedSecret` of `src/backend/browser-rust-pages.ts`). The agent names the fields; the app types the secret
//! into them. The secret goes only in the arguments of host calls: never in a snapshot, a log or an error text.
use super::protection::{CONNECTED_SAME_SITE, VIEW_CHANGED};
use super::text::{AppError, AppResult};
use super::{BrowserApp, lock};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Weak;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const STEP_LIMIT: Duration = Duration::from_secs(10);
const QUEUE_LIMIT: Duration = Duration::from_secs(60);
const RUN_LIMIT: Duration = Duration::from_secs(60);
const NEXT_PAGE_LIMIT: Duration = Duration::from_secs(5);
const NEXT_PAGE_POLL: Duration = Duration::from_millis(50);
const RELOAD_MS: u64 = 10_000;
const PAGE_CHANGED: &str = "Authentication page changed.";
const TARGET_CHANGED: &str = "Authentication target changed.";
const SUBMIT_TIMED_OUT: &str = "Authentication submission timed out.";
const RELOAD_TIMED_OUT: &str = "Authentication page reload timed out.";
const EXPIRED: &str = "Authentication request expired.";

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
  return { password: this.type === 'password' || (this.type === 'text' && !['', 'none'].includes(getComputedStyle(this).getPropertyValue('-webkit-text-security'))), oneTimeCode, hiddenPassword, network: performance.getEntriesByType('navigation')[0]?.workerStart === 0 };
}"#;

const HIDDEN_PASSWORD: &str = r#"function() {
  const shown = (element) => element.checkVisibility({ visibilityProperty: true });
  if (this.localName !== 'input' || this.type !== 'text' || !shown(this)) return null;
  const passwords = [...(this.form?.elements ?? [])].filter((element) => element.localName === 'input' && element.type === 'password');
  const [password] = passwords;
  return passwords.length === 1 && !shown(password) && !password.disabled && !password.readOnly ? password : null;
}"#;

const WRITE_HIDDEN: &str = r#"function(origin, text) {
  if (!this.isConnected || this.ownerDocument !== document || location.origin !== origin || this.disabled || this.readOnly || this.type !== 'password') throw new Error('Authentication target changed.');
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(this, text);
  this.dispatchEvent(new InputEvent('input', { bubbles: true, composed: true, inputType: 'insertText' }));
  if (this.value !== text) throw new Error('Authentication field did not keep the value.');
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

struct SecretField {
    target: Value,
    fingerprint: String,
    hidden: bool,
}

struct SecretForm {
    origin: String,
    inputs: Vec<SecretField>,
    button: Option<SecretField>,
    kinds: Vec<Value>,
    companion: Option<String>,
    served_by_worker: bool,
}

/// A prepared secure input of one tab.
pub(super) struct SecretEntry {
    tab_id: String,
    url: String,
    documents: u64,
    form: SecretForm,
    submission: String,
    method: String,
    confirmation: bool,
    with_code: bool,
    code_fields: usize,
    digits: u64,
}

impl SecretEntry {
    fn values(&self, secret: &str, vault: bool, code: Option<&str>) -> AppResult<Vec<String>> {
        let length = if vault && self.code_fields == 1 { 4..=12 } else { self.digits as usize..=self.digits as usize };
        let digits = |text: &str| length.contains(&text.chars().count()) && text.chars().all(|c| c.is_ascii_digit());
        if (self.method != "password" && !digits(secret)) || (self.with_code && (!vault || !code.is_some_and(digits))) {
            return Err(AppError::new("Enter the requested number of digits."));
        }
        let spread = |value: &str| -> Vec<String> {
            if self.code_fields == 1 { vec![value.to_string()] } else { value.chars().map(String::from).collect() }
        };
        if self.method != "password" {
            return Ok(spread(secret));
        }
        let mut values = vec![secret.to_string()];
        if self.confirmation {
            values.push(secret.to_string());
        } else if let Some(code) = code.filter(|_| self.with_code) {
            values.extend(spread(code));
        }
        Ok(values)
    }
}

struct SecretRun {
    app: Weak<BrowserApp>,
    tab_id: String,
    documents: u64,
    guarded: bool,
    ended: bool,
}

impl Drop for SecretRun {
    fn drop(&mut self) {
        let Some(app) = self.app.upgrade() else { return };
        if let Some(tab) = lock(&app.state).tab_mut(&self.tab_id) {
            tab.secret_running = false;
            if !self.ended && tab.documents == self.documents {
                tab.secret_document = true;
                tab.secret_shown = true;
            }
            tab.log.clear();
        }
        app.emit_changed();
        if self.guarded {
            let (runtime, tab_id) = (app.rt.clone(), self.tab_id.clone());
            runtime.spawn(async move {
                let service = &app;
                let end = service.enqueue(&tab_id, |host_id| async move { service.host_call("secretGuardEnd", json!({ "tabId": host_id })).await });
                let _ = end.await;
            });
        }
    }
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
    async fn secret_call(&self, host_id: &str, target: &Value, declaration: &str, args: Value, extra: Value) -> AppResult<Value> {
        let mut params = json!({ "tabId": host_id, "target": target, "function": declaration, "args": args, "frameWorld": true, "checkedTarget": true });
        if let (Some(params), Value::Object(extra)) = (params.as_object_mut(), extra) {
            params.extend(extra);
        }
        Ok(self.host_call("nodeCall", params).await?["value"].take())
    }

    async fn secret_print(&self, host_id: &str, target: &Value, extra: Value) -> Option<String> {
        self.secret_call(host_id, target, FINGERPRINT, json!([]), extra).await.ok()?.as_str().map(str::to_string)
    }

    fn secret_page_ended(&self, entry: &SecretEntry) -> bool {
        lock(&self.state).tab(&entry.tab_id).is_none_or(|tab| tab.documents != entry.documents)
    }

    fn secret_was_blocked(&self, entry: &SecretEntry) -> bool {
        lock(&self.state).tab(&entry.tab_id).is_some_and(|tab| tab.secret_blocked)
    }

    /// `prepareSecret(params)`: checks the tab and the field targets, and keeps them for `submit_agent_secret`.
    pub async fn prepare_agent_secret(&self, thread_id: &str, owner_agent_id: Option<&str>, args: &Value) -> AppResult<PreparedAgentSecret> {
        let tab_id = args.get("tabId").and_then(Value::as_str).ok_or_else(|| AppError::new("tabId is required."))?.to_string();
        if let Some(dialog) = self.require_free_tab(thread_id, owner_agent_id, &tab_id)? {
            return Err(AppError::new(dialog.refusal(thread_id, None)));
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
            targets.is_empty() || (digit_fields && (!login || targets.len() as u64 != digits + 1))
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
        let lone_password = method == "password" && targets.len() == 1;
        let tab = tab_id.as_str();
        let (read_targets, read_button, read_submission) = (&targets, submit_target.as_ref(), submission.as_str());
        let (url, documents, form, scripted) = self
            .enqueue_tool(tab, |host_id| async move {
                let url = self.host_call("url", json!({ "tabId": host_id })).await?["url"].as_str().unwrap_or_default().to_string();
                let Some(page) = web_origin(&url) else { return Err(AppError::new("Secure authentication requires HTTP or HTTPS.")) };
                self.require_isolated(tab, &page)?;
                self.discard_recording(&host_id).await;
                let documents = lock(&self.state).tab_mut(tab).map_or(0, |tab| {
                    tab.log.clear();
                    tab.documents
                });
                let read = self.read_secret_form(&host_id, read_targets, read_button, lone_password, read_submission);
                let form = tokio::time::timeout(STEP_LIMIT, read)
                    .await
                    .map_err(|_| failed("Authentication target resolution timed out."))?
                    .map_err(|error| failed(&error.message))?;
                if form.origin != page {
                    return Err(failed("The field target is in a frame of another site. Use browser takeover for this form."));
                }
                let scripted = self.agent_code_can_read(tab, &host_id, &[page], form.served_by_worker).await;
                if lock(&self.state).tab(tab).is_none_or(|tab| tab.documents != documents) {
                    return Err(failed(PAGE_CHANGED));
                }
                Ok((url, documents, form, scripted))
            })
            .await?;
        let flag = |index: usize, key: &str| form.kinds.get(index).is_some_and(|kind| kind[key] == json!(true));
        let confirmation = method == "password" && targets.len() == 2 && flag(1, "password");
        let with_code = method == "password" && targets.len() > 1 && !confirmation;
        if confirmation && !flag(0, "password") {
            return Err(failed("A password and its confirmation must both be password fields."));
        }
        if with_code && !login {
            return Err(failed("A password and its confirmation must both be password fields. A form that also asks for the authenticator code needs loginId."));
        }
        let code_fields = if method == "password" { targets.len() - 1 } else { targets.len() };
        let vault_fillable = form.companion.is_some()
            || (0..form.kinds.len()).all(|index| {
                if method == "password" && (index == 0 || confirmation) {
                    flag(index, "password")
                } else {
                    (method == "authenticator" || with_code) && flag(index, "oneTimeCode")
                }
            });
        let handle = format!("secret-{}", HANDLES.fetch_add(1, Ordering::Relaxed));
        let origin = form.origin.clone();
        let entry = SecretEntry { tab_id, url, documents, form, submission, method: method.clone(), confirmation, with_code, code_fields, digits };
        lock(&self.secrets).insert(handle.clone(), entry);
        Ok(PreparedAgentSecret {
            handle,
            method,
            origin,
            digits: if with_code { 6 } else { digits },
            agent_scripted_origin: scripted,
            vault_fillable,
            with_code,
        })
    }

    async fn read_secret_form(&self, host_id: &str, targets: &[Value], button: Option<&Value>, lone_password: bool, submission: &str) -> AppResult<SecretForm> {
        let mut form = SecretForm { origin: String::new(), inputs: vec![], button: None, kinds: vec![], companion: None, served_by_worker: false };
        let mut nodes = HashSet::new();
        for (index, target) in targets.iter().chain(button).enumerate() {
            let input = index < targets.len();
            let label = match (input, targets.len()) {
                (false, _) => "submitTarget".to_string(),
                (true, 1) => "The field target".to_string(),
                (true, _) => format!("Field target {}", index + 1),
            };
            let resolved = self.host_call("resolveTarget", json!({ "tabId": host_id, "target": target })).await;
            let resolved = resolved.map_err(|error| AppError::new(format!("{label}: {}", error.message)))?;
            let origin = self.secret_call(host_id, target, TARGET, json!([input]), json!({})).await.unwrap_or_default();
            let Some(origin) = origin.as_str().map(str::to_string) else {
                return Err(AppError::new(if input {
                    format!("{label} is not an enabled, editable password, text, tel, or number input of this page. Target the input itself, not its label or container.")
                } else {
                    format!("{label} is not on this page. Take a fresh snapshot and target the page's submit button.")
                }));
            };
            if index > 0 && origin != form.origin {
                return Err(AppError::new(format!("{label} is in another frame than the first field target. Target one form.")));
            }
            form.origin = origin;
            let print = self.secret_print(host_id, target, json!({})).await;
            let fingerprint = print.ok_or_else(|| AppError::new(format!("{label} is no longer available. Take a fresh snapshot.")))?;
            let mut field = SecretField { target: target.clone(), fingerprint, hidden: false };
            if !input {
                form.button = Some(field);
                continue;
            }
            if !nodes.insert(format!("{} {}", resolved["targetId"], resolved["backendNodeId"])) {
                return Err(AppError::new("Authentication fields must be distinct."));
            }
            let kind = self.secret_call(host_id, target, KIND, json!([]), json!({})).await?;
            field.hidden = kind["hiddenPassword"] == json!(true);
            form.served_by_worker |= kind["network"] != json!(true);
            form.kinds.push(kind);
            form.inputs.push(field);
        }
        if lone_password && form.kinds[0]["password"] != json!(true) {
            form.companion = self.secret_print(host_id, &targets[0], json!({ "through": HIDDEN_PASSWORD })).await;
        }
        if submission == "enter" && form.inputs.last().is_some_and(|field| field.hidden) {
            return Err(AppError::new(
                "The password field is hidden, so Enter cannot be pressed in it. Use submission=click with the page's sign-in button as submitTarget.",
            ));
        }
        Ok(form)
    }

    /// `secret.cancel()`.
    pub fn cancel_agent_secret(&self, handle: &str) {
        lock(&self.secrets).remove(handle);
    }

    /// `secret.submit(secret, vault, code)`: `"submitted"`, or `"takeover"` when the person must look at the page.
    pub async fn submit_agent_secret(&self, handle: &str, secret: &str, vault: bool, code: Option<&str>) -> Result<&'static str, String> {
        let tab_id = lock(&self.secrets).get(handle).map(|entry| entry.tab_id.clone()).ok_or_else(|| EXPIRED.to_string())?;
        // The reason that the agent may read: a known step of the secure input, never the secret or the page text.
        const REASONS: [&str; 7] = [
            PAGE_CHANGED,
            TARGET_CHANGED,
            "Authentication submit button is not ready.",
            "Authentication field did not keep the value.",
            SUBMIT_TIMED_OUT,
            RELOAD_TIMED_OUT,
            CONNECTED_SAME_SITE,
        ];
        let entered = self.enter_secret(handle, &tab_id, secret, vault, code).await;
        lock(&self.secrets).remove(handle);
        entered.map_err(|error| {
            REASONS.iter().find(|reason| error.message.contains(**reason)).map(|reason| (*reason).to_string()).unwrap_or_default()
        })
    }

    async fn enter_secret(&self, handle: &str, tab_id: &str, secret: &str, vault: bool, code: Option<&str>) -> AppResult<&'static str> {
        let (starts, started) = tokio::sync::oneshot::channel();
        let work = self.enqueue(tab_id, |host_id| async move {
            let _ = starts.send(());
            let run = self.run_secret(handle, host_id, secret, vault, code);
            tokio::time::timeout(RUN_LIMIT, run).await.map_err(|_| AppError::new(SUBMIT_TIMED_OUT))?
        });
        tokio::pin!(work);
        tokio::select! {
            biased;
            _ = started => {}
            done = &mut work => return done,
            () = tokio::time::sleep(QUEUE_LIMIT) => return Err(AppError::new(SUBMIT_TIMED_OUT)),
        }
        work.await
    }

    async fn run_secret(&self, handle: &str, host_id: String, secret: &str, vault: bool, code: Option<&str>) -> AppResult<&'static str> {
        let prepared = lock(&self.secrets).remove(handle).ok_or_else(|| AppError::new(EXPIRED))?;
        let entry = &prepared;
        let values = entry.values(secret, vault, code)?;
        let mut secrets = vec![secret.to_string()];
        secrets.extend(code.filter(|_| entry.with_code).map(str::to_string));
        let (values, secrets) = (&values, &secrets);
        self.require_isolated(&entry.tab_id, &entry.form.origin)?;
        if vault && self.agent_code_reaches(&entry.tab_id, std::slice::from_ref(&entry.form.origin)) {
            return Err(AppError::new(PAGE_CHANGED));
        }
        let mut run = {
            let mut s = lock(&self.state);
            let tab = s.tab_mut(&entry.tab_id).filter(|tab| tab.documents == entry.documents).ok_or_else(|| AppError::new(EXPIRED))?;
            tab.secret_running = true;
            tab.secret_blocked = false;
            tab.preview = None;
            SecretRun { app: self.me.clone(), tab_id: entry.tab_id.clone(), documents: entry.documents, guarded: vault, ended: false }
        };
        self.end_remote_views(&host_id, VIEW_CHANGED);
        if vault && let Err(error) = self.host_call("secretGuardStart", json!({ "tabId": host_id, "secrets": secrets })).await {
            let _ = self.host_call("secretGuardEnd", json!({ "tabId": host_id })).await;
            run.guarded = false;
            run.ended = true;
            return Err(error);
        }
        let entered = self.enter_and_clear(entry, &host_id, values, secrets, vault).await;
        let mut leaked = self.secret_was_blocked(entry);
        if vault {
            leaked |= self.host_call("secretGuardEnd", json!({ "tabId": host_id })).await.is_ok_and(|end| end["leaked"] == json!(true));
            run.guarded = false;
        }
        if self.secret_page_ended(entry) {
            let _ = self.host_call("historyClear", json!({ "tabId": host_id })).await;
            self.refresh_history(&entry.tab_id).await;
        }
        run.ended = true;
        self.refresh_info(&entry.tab_id, &host_id).await;
        entered?;
        Ok(if leaked { "takeover" } else { "submitted" })
    }

    async fn enter_and_clear(&self, entry: &SecretEntry, host_id: &str, values: &[String], secrets: &[String], vault: bool) -> AppResult<()> {
        let sent = AtomicBool::new(false);
        let entered = match tokio::time::timeout(STEP_LIMIT, self.type_secret(entry, host_id, values, vault, &sent)).await {
            Ok(entered) => entered,
            Err(_) if sent.load(Ordering::Relaxed) && self.secret_page_ended(entry) => Ok(()),
            Err(_) => Err(AppError::new(SUBMIT_TIMED_OUT)),
        };
        if entered.is_ok() {
            let end = Instant::now() + NEXT_PAGE_LIMIT;
            while Instant::now() < end && !self.secret_page_ended(entry) && !self.secret_was_blocked(entry) {
                tokio::time::sleep(NEXT_PAGE_POLL).await;
            }
        }
        if self.secret_page_ended(entry) {
            return entered;
        }
        let cleared = tokio::time::timeout(STEP_LIMIT, self.wipe_secret(entry, host_id, secrets)).await.unwrap_or(false);
        if self.secret_page_ended(entry) {
            return entered;
        }
        if !cleared && self.secret_was_blocked(entry) {
            let again = json!({ "tabId": host_id, "url": entry.url, "waitUntil": "load", "timeoutMs": RELOAD_MS });
            self.host_call("navigate", again).await.map_err(|_| AppError::new(RELOAD_TIMED_OUT))?;
            return entered;
        }
        for value in secrets {
            self.host_call("documentSecret", json!({ "tabId": host_id, "secret": value, "shown": !cleared })).await?;
        }
        if let Some(tab) = lock(&self.state).tab_mut(&entry.tab_id).filter(|tab| tab.documents == entry.documents) {
            tab.secret_document = true;
            tab.secret_shown |= !cleared;
        }
        entered
    }

    /// The page steps of `enter`: the fields are re-checked, then written, then the form goes.
    async fn type_secret(&self, entry: &SecretEntry, host_id: &str, values: &[String], vault: bool, sent: &AtomicBool) -> AppResult<()> {
        let form = &entry.form;
        let changed = || AppError::new(TARGET_CHANGED);
        let same_page = || if self.secret_page_ended(entry) { Err(AppError::new(PAGE_CHANGED)) } else { Ok(()) };
        for (index, field) in form.inputs.iter().chain(&form.button).enumerate() {
            let input = index < form.inputs.len();
            let valid = self.secret_call(host_id, &field.target, ENTER_VALID, json!([form.origin, input]), json!({})).await?;
            if valid != json!(true) || self.secret_print(host_id, &field.target, json!({})).await.as_ref() != Some(&field.fingerprint) {
                return Err(changed());
            }
        }
        let through = json!({ "through": HIDDEN_PASSWORD });
        if let Some(companion) = form.companion.as_ref().filter(|_| vault) {
            let first = &form.inputs[0].target;
            if self.secret_print(host_id, first, through.clone()).await.as_ref() != Some(companion) {
                return Err(changed());
            }
            self.secret_call(host_id, first, WRITE_HIDDEN, json!([form.origin, values[0]]), through).await?;
        } else {
            for (field, text) in form.inputs.iter().zip(values) {
                same_page()?;
                if field.hidden {
                    self.secret_call(host_id, &field.target, WRITE_HIDDEN, json!([form.origin, text]), json!({})).await?;
                    continue;
                }
                self.secret_call(host_id, &field.target, SELECT, json!([form.origin]), json!({ "focus": true, "insertText": text })).await?;
                same_page()?;
            }
        }
        if entry.submission == "on_input" || self.secret_page_ended(entry) {
            return Ok(());
        }
        if let Some(button) = &form.button {
            self.secret_call(host_id, &button.target, BUTTON_READY, json!([form.origin, button.fingerprint]), json!({})).await?;
            same_page()?;
            sent.store(true, Ordering::Relaxed);
            self.host_call("click", json!({ "tabId": host_id, "target": button.target, "checkedTarget": true })).await?;
            return Ok(());
        }
        let last = form.inputs.last().ok_or_else(changed)?;
        if self.secret_print(host_id, &last.target, json!({})).await.as_ref() != Some(&last.fingerprint) {
            return Err(changed());
        }
        self.secret_call(host_id, &last.target, "function() { return true; }", json!([]), json!({ "focus": true })).await?;
        sent.store(true, Ordering::Relaxed);
        self.host_call("press", json!({ "tabId": host_id, "key": "Enter" })).await?;
        Ok(())
    }

    /// `clear(secrets)`: the fields are emptied and the page holds no copy of the secret.
    async fn wipe_secret(&self, entry: &SecretEntry, host_id: &str, secrets: &[String]) -> bool {
        let done = |answer: AppResult<Value>, wanted: bool| answer.ok() == Some(json!(wanted));
        let form = &entry.form;
        for field in &form.inputs {
            if !done(self.secret_call(host_id, &field.target, WIPE, json!([]), json!({})).await, true) {
                return false;
            }
        }
        let first = &form.inputs[0].target;
        if form.companion.is_some() && !done(self.secret_call(host_id, first, WIPE, json!([]), json!({ "through": HIDDEN_PASSWORD })).await, true) {
            return false;
        }
        for value in secrets {
            let scan = self.host_call("automationCall", json!({ "tabId": host_id, "function": SCAN, "args": [value] })).await;
            if !done(scan.map(|mut answer| answer["value"].take()), false) {
                return false;
            }
        }
        true
    }
}
