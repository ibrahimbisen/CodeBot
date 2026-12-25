use super::inputs::decode_save_input;
use super::csv::{ParsedCsv, parse_login_csv};
use super::inputs::{
    ContactFields, SaveInput, SaveItem, SaveScope, SecretField, SecretRequest, VAULT_AGENT_SCOPE_LIMIT, VAULT_NOTES_LIMIT,
    VAULT_PASSWORD_LIMIT, VAULT_TEXT_LIMIT, vault_website,
};
use super::store::{Change, StoredApiKey, StoredCard, StoredContact, StoredLogin, VaultRecord, VaultStore};
use super::totp::{normalize_two_step_key, parse_two_step_key, two_step_code, two_step_key_secret, two_step_remaining_ms};
use crate::cipher::SecretCipher;
use crate::error::ConnError;
use crate::events::Events;
use codebot_catalog::password::website_url;
use codebot_catalog::skills::js_trim;
use codebot_services::js_len;
use serde_json::{Map, Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

pub const CHANGED: &str = "vault:changed";
pub const VAULT_CSV_LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultStatus {
    Ready,
    Unavailable,
    Unreadable,
}

impl VaultStatus {
    pub fn name(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Unavailable => "unavailable",
            Self::Unreadable => "unreadable",
        }
    }
}

fn refuse(key: &str) -> ConnError {
    ConnError::text(key)
}

fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub fn card_brand(number: &str) -> Option<&'static str> {
    let digit = |index: usize| number.as_bytes().get(index).copied();
    let starts = |prefix: &str| number.starts_with(prefix);
    if starts("4") {
        return Some("visa");
    }
    let two = number.get(..2).and_then(|head| head.parse::<u32>().ok());
    let three = number.get(..3).and_then(|head| head.parse::<u32>().ok());
    let four = number.get(..4).and_then(|head| head.parse::<u32>().ok());
    let all_digits = |count: usize| (0..count).all(|index| digit(index).is_some_and(|b| b.is_ascii_digit()));
    let mastercard = (all_digits(2) && two.is_some_and(|n| (51..=55).contains(&n)))
        || (all_digits(3) && three.is_some_and(|n| (222..=229).contains(&n) || (230..=269).contains(&n) || n == 270 || n == 271))
        || (all_digits(4) && four == Some(2720));
    if mastercard {
        return Some("mastercard");
    }
    if starts("34") || starts("37") {
        return Some("amex");
    }
    if starts("6011") || starts("65") || (all_digits(3) && three.is_some_and(|n| (644..=649).contains(&n))) {
        return Some("discover");
    }
    None
}

fn js_slice_end(text: &str, count: usize) -> &str {
    let units: Vec<(usize, char)> = text.char_indices().collect();
    let mut taken = 0;
    let mut start = text.len();
    for (index, c) in units.iter().rev() {
        let width = c.len_utf16();
        if taken + width > count {
            break;
        }
        taken += width;
        start = *index;
    }
    &text[start..]
}

fn js_slice_start(text: &str, count: usize) -> &str {
    let mut taken = 0;
    for (index, c) in text.char_indices() {
        let width = c.len_utf16();
        if taken + width > count {
            return &text[..index];
        }
        taken += width;
    }
    text
}

fn login_title(website: &str) -> String {
    website_url(website).and_then(|url| url.host_str().map(str::to_owned)).unwrap_or_else(|| website.to_owned())
}

fn scheme_of(website: &str) -> Option<String> {
    website_url(website).map(|url| url.scheme().to_owned())
}

fn same_scheme(left: &str, right: &str) -> bool {
    scheme_of(left) == scheme_of(right)
}

fn url_host(url: &url::Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

fn login_host(website: &str) -> Option<String> {
    website_url(website).map(|url| {
        let host = url_host(&url);
        host.strip_prefix("www.").map(str::to_owned).unwrap_or(host)
    })
}

fn origin_of(existing: Option<Option<&String>>, added_by: Option<&str>) -> Option<String> {
    match existing {
        Some(name) => name.cloned(),
        None => added_by.map(str::to_owned),
    }
}

fn scope_of(existing: Option<Option<&Vec<String>>>, input: &SaveScope) -> Option<Vec<String>> {
    match input {
        SaveScope::Absent => existing.flatten().cloned(),
        SaveScope::Everyone => None,
        SaveScope::Agents(agents) => Some(agents.clone()),
    }
}

fn same_reader(a: Option<&Vec<String>>, b: Option<&Vec<String>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.iter().any(|agent| b.contains(agent)),
        (a, b) => a.is_none() && b.is_none(),
    }
}

fn replace_or_add<T: Clone>(items: &[T], item: T, id_of: impl Fn(&T) -> &str) -> Vec<T> {
    let id = id_of(&item).to_owned();
    if items.iter().any(|current| id_of(current) == id) {
        items.iter().map(|current| if id_of(current) == id { item.clone() } else { current.clone() }).collect()
    } else {
        let mut next = items.to_vec();
        next.push(item);
        next
    }
}

fn find<'a, T>(items: &'a [T], id: &str, id_of: impl Fn(&T) -> &str) -> Result<&'a T, ConnError> {
    items.iter().find(|item| id_of(item) == id).ok_or_else(|| refuse("error.vault.itemMissing"))
}

fn item_exists(record: &VaultRecord, id: &str) -> bool {
    record.logins.iter().any(|item| item.id == id)
        || record.cards.iter().any(|item| item.id == id)
        || record.contacts.iter().any(|item| item.id == id)
        || record.api_keys.iter().any(|item| item.id == id)
}

fn without(record: &VaultRecord, id: &str) -> VaultRecord {
    VaultRecord {
        logins: record.logins.iter().filter(|item| item.id != id).cloned().collect(),
        cards: record
            .cards
            .iter()
            .filter(|item| item.id != id)
            .map(|card| {
                let mut card = card.clone();
                if card.billing_contact_id.as_deref() == Some(id) {
                    card.billing_contact_id = None;
                }
                card
            })
            .collect(),
        contacts: record.contacts.iter().filter(|item| item.id != id).cloned().collect(),
        api_keys: record.api_keys.iter().filter(|item| item.id != id).cloned().collect(),
    }
}

fn same_login_edits(record: &VaultRecord, input: &SaveInput, allows: &dyn Fn(&StoredLogin) -> bool) -> Vec<SaveInput> {
    let SaveItem::Login { id: None, website, notes, password: Some(password), two_step_key, username } = &input.item else {
        return Vec::new();
    };
    let Some(host) = login_host(website) else {
        return Vec::new();
    };
    record
        .logins
        .iter()
        .filter(|login| allows(login) && &login.username == username && login_host(&login.website).as_deref() == Some(host.as_str()) && same_scheme(&login.website, website))
        .enumerate()
        .map(|(index, login)| {
            let scope = match (&input.scope, &login.agents) {
                (SaveScope::Agents(agents), Some(saved)) if index == 0 => {
                    let mut merged: Vec<String> = Vec::new();
                    for agent in agents.iter().chain(saved.iter()) {
                        if !merged.contains(agent) {
                            merged.push(agent.clone());
                        }
                    }
                    merged.truncate(VAULT_AGENT_SCOPE_LIMIT);
                    SaveScope::Agents(merged)
                }
                _ => SaveScope::Absent,
            };
            SaveInput {
                item: SaveItem::Login {
                    id: Some(login.id.clone()),
                    website: login.website.clone(),
                    username: login.username.clone(),
                    notes: if notes.is_empty() { login.notes.clone() } else { notes.clone() },
                    password: Some(password.clone()),
                    two_step_key: two_step_key.clone(),
                },
                scope,
            }
        })
        .collect()
}

fn put_login(record: &VaultRecord, input: &SaveInput, added_by: Option<&str>) -> Result<StoredLogin, ConnError> {
    let SaveItem::Login { id, website, username, notes, password, two_step_key } = &input.item else {
        unreachable!("a login input");
    };
    let existing = id.as_deref().map(|id| find(&record.logins, id, |item| &item.id)).transpose()?;
    let password = password.clone().or_else(|| existing.map(|login| login.password.clone())).filter(|password| !password.is_empty());
    let Some(password) = password else {
        return Err(refuse("error.vault.passwordRequired"));
    };
    let two_step_key = match two_step_key {
        None => existing.and_then(|login| login.two_step_key.clone()),
        Some(key) => Some(key.clone()),
    };
    Ok(StoredLogin {
        id: existing.map_or_else(uuid, |login| login.id.clone()),
        website: website.clone(),
        username: username.clone(),
        password,
        notes: notes.clone(),
        two_step_key: two_step_key.filter(|key| !key.is_empty()),
        added_by: origin_of(existing.map(|login| login.added_by.as_ref()), added_by),
        agents: scope_of(existing.map(|login| login.agents.as_ref()), &input.scope),
    })
}

fn put_card(record: &VaultRecord, input: &SaveInput, added_by: Option<&str>) -> Result<StoredCard, ConnError> {
    let SaveItem::Card { id, label, name_on_card, exp_month, exp_year, billing_contact_id, number, security_code, fill_sites } = &input.item else {
        unreachable!("a card input");
    };
    let existing = id.as_deref().map(|id| find(&record.cards, id, |item| &item.id)).transpose()?;
    let number = number.clone().or_else(|| existing.map(|card| card.number.clone())).filter(|number| !number.is_empty());
    let Some(number) = number else {
        return Err(refuse("error.vault.cardNumberInvalid"));
    };
    if let Some(contact) = billing_contact_id
        && !record.contacts.iter().any(|item| &item.id == contact)
    {
        return Err(refuse("error.vault.contactMissing"));
    }
    let kept_sites: Vec<_> = existing
        .and_then(|card| card.fill_sites.clone())
        .unwrap_or_default()
        .into_iter()
        .filter(|site| fill_sites.as_ref().is_none_or(|kept| kept.contains(&site.page)))
        .collect();
    Ok(StoredCard {
        id: existing.map_or_else(uuid, |card| card.id.clone()),
        label: label.clone(),
        name_on_card: name_on_card.clone(),
        number,
        exp_month: *exp_month as f64,
        exp_year: *exp_year as f64,
        security_code: security_code.clone().or_else(|| existing.map(|card| card.security_code.clone())).unwrap_or_default(),
        billing_contact_id: billing_contact_id.clone(),
        fill_sites: (!kept_sites.is_empty()).then_some(kept_sites),
        added_by: origin_of(existing.map(|card| card.added_by.as_ref()), added_by),
        agents: scope_of(existing.map(|card| card.agents.as_ref()), &input.scope),
    })
}

fn put_contact(record: &VaultRecord, input: &SaveInput, added_by: Option<&str>) -> Result<StoredContact, ConnError> {
    let SaveItem::Contact { id, fields } = &input.item else {
        unreachable!("a contact input");
    };
    let existing = id.as_deref().map(|id| find(&record.contacts, id, |item| &item.id)).transpose()?;
    let ContactFields { label, full_name, address, address2, city, region, postal_code, country, phone, email } = fields.clone();
    Ok(StoredContact {
        id: existing.map_or_else(uuid, |contact| contact.id.clone()),
        label,
        full_name,
        address,
        address2,
        city,
        region,
        postal_code,
        country,
        phone,
        email,
        added_by: origin_of(existing.map(|contact| contact.added_by.as_ref()), added_by),
        agents: scope_of(existing.map(|contact| contact.agents.as_ref()), &input.scope),
    })
}

fn put_api_key(record: &VaultRecord, input: &SaveInput, added_by: Option<&str>) -> Result<StoredApiKey, ConnError> {
    let SaveItem::ApiKey { id, name, notes, key } = &input.item else {
        unreachable!("an API key input");
    };
    let existing = id.as_deref().map(|id| find(&record.api_keys, id, |item| &item.id)).transpose()?;
    let key = key.clone().or_else(|| existing.map(|item| item.key.clone())).filter(|key| !key.is_empty());
    let Some(key) = key else {
        return Err(refuse("error.vault.apiKeyRequired"));
    };
    let agents = scope_of(existing.map(|item| item.agents.as_ref()), &input.scope);
    let other = record
        .api_keys
        .iter()
        .any(|item| &item.name == name && Some(item.id.as_str()) != existing.map(|item| item.id.as_str()) && same_reader(agents.as_ref(), item.agents.as_ref()));
    if other {
        return Err(refuse(if agents.is_none() { "error.vault.apiKeyNameTaken" } else { "error.vault.apiKeyAgentTaken" }));
    }
    Ok(StoredApiKey {
        id: existing.map_or_else(uuid, |item| item.id.clone()),
        name: name.clone(),
        key,
        notes: notes.clone(),
        added_by: origin_of(existing.map(|item| item.added_by.as_ref()), added_by),
        agents,
    })
}

pub fn put(record: &VaultRecord, input: &SaveInput, added_by: Option<&str>) -> Result<(VaultRecord, String), ConnError> {
    let mut next = record.clone();
    let id = match &input.item {
        SaveItem::Login { .. } => {
            let login = put_login(record, input, added_by)?;
            let id = login.id.clone();
            next.logins = replace_or_add(&record.logins, login, |item| &item.id);
            id
        }
        SaveItem::Card { .. } => {
            let card = put_card(record, input, added_by)?;
            let id = card.id.clone();
            next.cards = replace_or_add(&record.cards, card, |item| &item.id);
            id
        }
        SaveItem::Contact { .. } => {
            let contact = put_contact(record, input, added_by)?;
            let id = contact.id.clone();
            next.contacts = replace_or_add(&record.contacts, contact, |item| &item.id);
            id
        }
        SaveItem::ApiKey { .. } => {
            let api_key = put_api_key(record, input, added_by)?;
            let id = api_key.id.clone();
            next.api_keys = replace_or_add(&record.api_keys, api_key, |item| &item.id);
            id
        }
    };
    Ok((next, id))
}

pub fn put_new(record: &VaultRecord, input: &SaveInput, allows: &dyn Fn(&StoredLogin) -> bool, added_by: Option<&str>) -> Result<(VaultRecord, String), ConnError> {
    let edits = same_login_edits(record, input, allows);
    let Some(first) = edits.first().and_then(|edit| edit.item.id().map(str::to_owned)) else {
        return put(record, input, added_by);
    };
    let mut next = record.clone();
    for edit in &edits {
        next = put(&next, edit, added_by)?.0;
    }
    Ok((next, first))
}

fn insert_scope(map: &mut Map<String, Value>, added_by: Option<&String>, agents: Option<&Vec<String>>) {
    if let Some(name) = added_by {
        map.insert("addedBy".into(), json!(name));
    }
    if let Some(agents) = agents {
        map.insert("agents".into(), json!(agents));
    }
}

fn number(value: f64) -> Value {
    codebot_services::js::number_value(value)
}

pub fn summary(record: &VaultRecord) -> Vec<Value> {
    let mut items = Vec::new();
    for login in &record.logins {
        let mut map = Map::new();
        map.insert("id".into(), json!(login.id));
        insert_scope(&mut map, login.added_by.as_ref(), login.agents.as_ref());
        map.insert("kind".into(), json!("login"));
        map.insert("website".into(), json!(login.website));
        map.insert("username".into(), json!(login.username));
        map.insert("notes".into(), json!(login.notes));
        map.insert("hasPassword".into(), json!(!login.password.is_empty()));
        map.insert("hasTwoStep".into(), json!(login.two_step_key.as_deref().is_some_and(|key| !key.is_empty())));
        items.push(Value::Object(map));
    }
    for card in &record.cards {
        let mut map = Map::new();
        map.insert("id".into(), json!(card.id));
        insert_scope(&mut map, card.added_by.as_ref(), card.agents.as_ref());
        map.insert("kind".into(), json!("card"));
        map.insert("label".into(), json!(card.label));
        map.insert("nameOnCard".into(), json!(card.name_on_card));
        map.insert("brand".into(), json!(card_brand(&card.number)));
        map.insert("last4".into(), json!(js_slice_end(&card.number, 4)));
        map.insert("expMonth".into(), number(card.exp_month));
        map.insert("expYear".into(), number(card.exp_year));
        map.insert("billingContactId".into(), json!(card.billing_contact_id));
        map.insert("fillSites".into(), json!(card.fill_sites.iter().flatten().map(|site| site.page.clone()).collect::<Vec<_>>()));
        items.push(Value::Object(map));
    }
    for contact in &record.contacts {
        let mut map = Map::new();
        map.insert("id".into(), json!(contact.id));
        for (name, value) in [
            ("label", &contact.label),
            ("fullName", &contact.full_name),
            ("address", &contact.address),
            ("address2", &contact.address2),
            ("city", &contact.city),
            ("region", &contact.region),
            ("postalCode", &contact.postal_code),
            ("country", &contact.country),
            ("phone", &contact.phone),
            ("email", &contact.email),
        ] {
            map.insert(name.into(), json!(value));
        }
        insert_scope(&mut map, contact.added_by.as_ref(), contact.agents.as_ref());
        map.insert("kind".into(), json!("contact"));
        items.push(Value::Object(map));
    }
    for api_key in &record.api_keys {
        let mut map = Map::new();
        map.insert("id".into(), json!(api_key.id));
        insert_scope(&mut map, api_key.added_by.as_ref(), api_key.agents.as_ref());
        map.insert("kind".into(), json!("apiKey"));
        map.insert("name".into(), json!(api_key.name));
        map.insert("notes".into(), json!(api_key.notes));
        map.insert("hasKey".into(), json!(!api_key.key.is_empty()));
        items.push(Value::Object(map));
    }
    items
}

pub struct ImportCount {
    pub imported: usize,
    pub skipped: usize,
}

pub fn import_rows(record: &VaultRecord, parsed: &ParsedCsv) -> (Change, ImportCount) {
    let mut logins = record.logins.clone();
    let mut imported = 0;
    let mut skipped = parsed.other_rows;
    for row in &parsed.logins {
        let website = vault_website(&row.website);
        let valid = website.as_deref().is_some_and(|website| js_len(website) <= VAULT_TEXT_LIMIT)
            && !js_trim(&row.password).is_empty()
            && js_len(&row.username) <= VAULT_TEXT_LIMIT
            && js_len(&row.password) <= VAULT_PASSWORD_LIMIT;
        let Some(website) = website.filter(|_| valid) else {
            skipped += 1;
            continue;
        };
        let two_step_key = if row.two_step_key.is_empty() { None } else { normalize_two_step_key(&row.two_step_key) };
        let title = login_title(&website);
        let duplicate = logins.iter().position(|login| {
            login_title(&login.website) == title && same_scheme(&login.website, &website) && login.username == row.username && login.password == row.password
        });
        if let Some(index) = duplicate {
            let saved = &logins[index];
            let missing_key = saved.two_step_key.as_deref().is_none_or(str::is_empty);
            match two_step_key {
                Some(key) if missing_key => {
                    logins[index].two_step_key = Some(key);
                    imported += 1;
                }
                _ => skipped += 1,
            }
            continue;
        }
        logins.push(StoredLogin {
            id: uuid(),
            website,
            username: row.username.clone(),
            password: row.password.clone(),
            notes: js_slice_start(&row.notes, VAULT_NOTES_LIMIT).to_owned(),
            two_step_key,
            added_by: None,
            agents: None,
        });
        imported += 1;
    }
    let change = if imported > 0 { Change::Next(VaultRecord { logins, ..record.clone() }) } else { Change::Same };
    (change, ImportCount { imported, skipped })
}

/// Groups of four characters with a space between (`value.replace(/(.{4})(?=.)/gu, "$1 ")`).
fn grouped(value: &str, separator: char) -> String {
    let mut out = String::with_capacity(value.len() + value.len() / 4);
    for (index, character) in value.chars().enumerate() {
        if index > 0 && index % 4 == 0 {
            out.push(separator);
        }
        out.push(character);
    }
    out
}

/// `registerSecrets(record)` of src/main/vault-service.ts: every secret of the vault goes to the log and transcript
/// redaction (the passwords, the two-step keys and their grouped forms, the card numbers with spaces and dashes, the API
/// keys).
pub fn register_secrets(record: &VaultRecord) {
    use codebot_runtime::redaction::register_secret_values;
    register_secret_values(record.logins.iter().map(|login| login.password.as_str()), true);
    let two_step: Vec<String> = record
        .logins
        .iter()
        .filter_map(|login| login.two_step_key.as_deref().filter(|key| !key.is_empty()))
        .filter_map(|key| {
            let secret = two_step_key_secret(key)?;
            let spaced = grouped(&secret, ' ');
            Some([key.to_owned(), secret.to_lowercase(), secret, spaced.to_lowercase(), spaced])
        })
        .flatten()
        .collect();
    register_secret_values(two_step.iter().map(String::as_str), false);
    let numbers: Vec<String> = record.cards.iter().flat_map(|card| [card.number.clone(), grouped(&card.number, ' '), grouped(&card.number, '-')]).collect();
    register_secret_values(numbers.iter().map(String::as_str), false);
    register_secret_values(record.api_keys.iter().map(|item| item.key.as_str()), true);
}

pub type OwnItemsOnly = Arc<dyn Fn(&str) -> bool + Send + Sync>;
pub type ChangeHook = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentApiKey {
    pub name: String,
    pub value: String,
    pub own: bool,
}

pub struct VaultService {
    own_items_only: OnceLock<OwnItemsOnly>,
    change_hook: OnceLock<ChangeHook>,
    loaded: AtomicBool,
    store: Arc<VaultStore>,
    cipher: Arc<dyn SecretCipher>,
    status: Mutex<VaultStatus>,
    loading: tokio::sync::Mutex<()>,
    events: Arc<Events>,
}

impl VaultService {
    pub fn new(store: VaultStore, cipher: Arc<dyn SecretCipher>, events: Arc<Events>) -> Arc<Self> {
        Arc::new(Self { own_items_only: OnceLock::new(), change_hook: OnceLock::new(), loaded: AtomicBool::new(false), store: Arc::new(store), cipher, status: Mutex::new(VaultStatus::Ready), loading: tokio::sync::Mutex::new(()), events })
    }

    pub fn set_own_items_only(&self, rule: OwnItemsOnly) {
        let _ = self.own_items_only.set(rule);
    }

    pub fn set_change_hook(&self, hook: ChangeHook) {
        let _ = self.change_hook.set(hook);
        if self.loaded.load(Ordering::SeqCst) {
            self.changed();
        }
    }

    fn changed(&self) {
        if let Some(hook) = self.change_hook.get() {
            hook();
        }
    }

    pub fn own_items_only(&self, agent_id: &str) -> bool {
        self.own_items_only.get().is_some_and(|rule| rule(agent_id))
    }

    pub fn status(&self) -> VaultStatus {
        *self.status.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_status(&self, status: VaultStatus) {
        *self.status.lock().unwrap_or_else(PoisonError::into_inner) = status;
    }

    pub fn load(&self) -> VaultStatus {
        if !self.cipher.can_persist() {
            if self.status() != VaultStatus::Unavailable {
                tracing::warn!(target: "vault", "The secret storage of this computer is not available, so the Vault is closed.");
            }
            self.set_status(VaultStatus::Unavailable);
            return VaultStatus::Unavailable;
        }
        let status = if self.store.load() { VaultStatus::Ready } else { VaultStatus::Unreadable };
        self.set_status(status);
        register_secrets(&self.store.read());
        status
    }

    pub async fn load_async(self: &Arc<Self>) -> VaultStatus {
        let service = Arc::clone(self);
        let status = tokio::task::spawn_blocking(move || service.load()).await.unwrap_or(VaultStatus::Unreadable);
        self.loaded.store(true, Ordering::SeqCst);
        self.changed();
        status
    }

    pub fn state(&self) -> Value {
        let status = self.status();
        let items = if status == VaultStatus::Ready { summary(&self.store.read()) } else { Vec::new() };
        json!({ "status": status.name(), "items": items, "agentScope": true })
    }

    async fn emit(&self) {
        self.events.send(CHANGED, self.state());
        self.changed();
    }

    pub async fn reload(self: &Arc<Self>) -> Value {
        let _permit = self.loading.lock().await;
        let before = self.status();
        if before != VaultStatus::Ready && self.load_async().await != before {
            self.emit().await;
        }
        self.state()
    }

    fn require_change(&self) -> Result<(), ConnError> {
        match self.status() {
            VaultStatus::Unavailable => Err(refuse("error.vault.unavailable")),
            VaultStatus::Unreadable => Err(refuse("error.vault.unreadable")),
            VaultStatus::Ready => Ok(()),
        }
    }

    async fn change<F>(&self, change: F) -> Result<(), ConnError>
    where
        F: FnOnce(&VaultRecord) -> Result<Change, ConnError> + Send + 'static,
    {
        self.require_change()?;
        if let Some(next) = self.store.update(change).await? {
            register_secrets(&next);
            self.emit().await;
        }
        Ok(())
    }

    pub async fn save(&self, input: SaveInput) -> Result<Value, ConnError> {
        self.change(move |record| put_new(record, &input, &|_| true, None).map(|(next, _)| Change::Next(next))).await?;
        Ok(self.state())
    }

    pub async fn delete(&self, id: String) -> Result<Value, ConnError> {
        self.change(move |record| if item_exists(record, &id) { Ok(Change::Next(without(record, &id))) } else { Err(refuse("error.vault.itemMissing")) }).await?;
        Ok(self.state())
    }

    pub fn reveal(&self, request: &SecretRequest) -> Result<String, ConnError> {
        self.require_change()?;
        let record = self.store.read();
        let found = match request.field {
            SecretField::Password => record.logins.iter().find(|item| item.id == request.id).map(|login| login.password.clone()),
            SecretField::Number | SecretField::SecurityCode => record.cards.iter().find(|item| item.id == request.id).map(|card| {
                if request.field == SecretField::Number { card.number.clone() } else { card.security_code.clone() }
            }),
            SecretField::Key => record.api_keys.iter().find(|item| item.id == request.id).map(|item| item.key.clone()),
        };
        found.ok_or_else(|| refuse("error.vault.itemMissing"))
    }

    pub async fn import_csv(&self, source: String) -> Result<Value, ConnError> {
        let parsed = parse_login_csv(&source)?;
        let counts = Arc::new(Mutex::new((0usize, 0usize)));
        let seen = Arc::clone(&counts);
        self.change(move |record| {
            let (change, count) = import_rows(record, &parsed);
            *seen.lock().unwrap_or_else(PoisonError::into_inner) = (count.imported, count.skipped);
            Ok(change)
        })
        .await?;
        let (imported, skipped) = *counts.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(json!({ "imported": imported, "skipped": skipped, "state": self.state() }))
    }

    pub async fn reset(self: &Arc<Self>) -> Result<Value, ConnError> {
        let _permit = self.loading.lock().await;
        let cipher = Arc::clone(&self.cipher);
        let can_persist = tokio::task::spawn_blocking(move || cipher.can_persist()).await.unwrap_or(false);
        if !can_persist {
            self.set_status(VaultStatus::Unavailable);
            return Ok(self.state());
        }
        self.store.clear().await?;
        self.set_status(VaultStatus::Ready);
        self.emit().await;
        Ok(self.state())
    }

    pub fn codes_at(&self, at: u64) -> Value {
        if self.status() != VaultStatus::Ready {
            return json!({ "codes": [] });
        }
        let codes: Vec<Value> = self
            .store
            .read()
            .logins
            .iter()
            .filter_map(|login| {
                let key = parse_two_step_key(login.two_step_key.as_deref().filter(|key| !key.is_empty())?)?;
                Some(json!({
                    "id": login.id,
                    "code": two_step_code(&key, at),
                    "period": key.period,
                    "remainingMs": two_step_remaining_ms(key.period, at),
                }))
            })
            .collect();
        json!({ "codes": codes })
    }

    pub fn codes(&self) -> Value {
        self.codes_at(crate::serde_js::now_ms())
    }

    pub fn record(&self) -> Arc<VaultRecord> {
        self.store.read()
    }
}

// ---- The writes of an agent (`vaultItems` of `src/main/vault-service.ts`) ----

pub fn allows_agent(agents: Option<&Vec<String>>, agent_id: &str, own_only: bool) -> bool {
    agents.map_or(!own_only, |list| list.iter().any(|id| id == agent_id))
}

fn saved_for(scope: SaveScope, agent_id: &str, own_only: bool, created: bool) -> SaveScope {
    if own_only && created { SaveScope::Agents(vec![agent_id.to_owned()]) } else { scope }
}

fn only_for(agents: Option<&Vec<String>>, agent_id: &str) -> bool {
    agents.is_some_and(|list| list.len() == 1 && list[0] == agent_id)
}

/// `#forAgent(record, agentId)`: the items that the agent may use.
fn for_agent(record: &VaultRecord, agent_id: &str, own_only: bool) -> VaultRecord {
    VaultRecord {
        logins: record.logins.iter().filter(|item| allows_agent(item.agents.as_ref(), agent_id, own_only)).cloned().collect(),
        cards: record.cards.iter().filter(|item| allows_agent(item.agents.as_ref(), agent_id, own_only)).cloned().collect(),
        contacts: record.contacts.iter().filter(|item| allows_agent(item.agents.as_ref(), agent_id, own_only)).cloned().collect(),
        api_keys: record.api_keys.iter().filter(|item| allows_agent(item.agents.as_ref(), agent_id, own_only)).cloned().collect(),
    }
}

/// `itemName(record, id)`: `{ id, kind, name }`.
fn item_name(record: &VaultRecord, id: &str) -> Option<Value> {
    let named = |kind: &str, name: String| Some(json!({ "id": id, "kind": kind, "name": name }));
    if let Some(login) = record.logins.iter().find(|item| item.id == id) {
        return named("login", login_title(&login.website));
    }
    if let Some(card) = record.cards.iter().find(|item| item.id == id) {
        let name = if card.label.is_empty() { format!("\u{2022}\u{2022}\u{2022}\u{2022} {}", js_slice_end(&card.number, 4)) } else { card.label.clone() };
        return named("card", name);
    }
    if let Some(contact) = record.contacts.iter().find(|item| item.id == id) {
        let name = [&contact.label, &contact.full_name, &contact.email].into_iter().find(|text| !text.is_empty()).cloned().unwrap_or_else(|| contact.address.clone());
        return named("contact", name);
    }
    record.api_keys.iter().find(|item| item.id == id).and_then(|item| named("apiKey", item.name.clone()))
}

fn kind_of(named: &Value) -> &str {
    named.get("kind").and_then(Value::as_str).unwrap_or_default()
}

/// `agentSaveInput(record, change)`.
fn agent_save_input(record: &VaultRecord, change: &Value) -> Result<SaveInput, ConnError> {
    let given = |name: &str| change.get(name).filter(|value| !value.is_null());
    let text_of = |name: &str| given(name).and_then(Value::as_str).map(str::to_owned);
    let id = text_of("id");
    let input = match change.get("kind").and_then(Value::as_str) {
        Some("contact") => {
            let existing = id.as_deref().map(|id| find(&record.contacts, id, |item| &item.id)).transpose()?;
            let fields = change.get("fields").cloned().unwrap_or_else(|| json!({}));
            let pick = |name: &str, saved: Option<&String>| fields.get(name).and_then(Value::as_str).map(str::to_owned).or_else(|| saved.cloned()).unwrap_or_default();
            json!({
                "kind": "contact",
                "id": existing.map(|item| item.id.clone()),
                "label": pick("label", existing.map(|c| &c.label)),
                "fullName": pick("fullName", existing.map(|c| &c.full_name)),
                "address": pick("address", existing.map(|c| &c.address)),
                "address2": pick("address2", existing.map(|c| &c.address2)),
                "city": pick("city", existing.map(|c| &c.city)),
                "region": pick("region", existing.map(|c| &c.region)),
                "postalCode": pick("postalCode", existing.map(|c| &c.postal_code)),
                "country": pick("country", existing.map(|c| &c.country)),
                "phone": pick("phone", existing.map(|c| &c.phone)),
                "email": pick("email", existing.map(|c| &c.email)),
            })
        }
        Some("login") => {
            let existing = find(&record.logins, id.as_deref().unwrap_or_default(), |item| &item.id)?;
            let mut item = json!({
                "kind": "login",
                "id": existing.id,
                "website": existing.website,
                "username": text_of("username").unwrap_or_else(|| existing.username.clone()),
                "notes": existing.notes,
                "password": given("password").cloned().unwrap_or(Value::Null),
            });
            if let Some(key) = change.get("twoStepKey") {
                item["twoStepKey"] = key.clone();
            }
            item
        }
        Some("card") => {
            let existing = find(&record.cards, id.as_deref().unwrap_or_default(), |item| &item.id)?;
            json!({
                "kind": "card",
                "id": existing.id,
                "label": text_of("label").unwrap_or_else(|| existing.label.clone()),
                "nameOnCard": text_of("nameOnCard").unwrap_or_else(|| existing.name_on_card.clone()),
                "expMonth": given("expMonth").cloned().unwrap_or_else(|| number(existing.exp_month)),
                "expYear": given("expYear").cloned().unwrap_or_else(|| number(existing.exp_year)),
                "billingContactId": change.get("billingContactId").cloned().unwrap_or_else(|| json!(existing.billing_contact_id)),
                "number": null,
                "securityCode": null,
            })
        }
        _ => return Err(ConnError::new("Invalid Vault item kind.")),
    };
    decode_save_input(&input)
}

fn same_origin_login(item: &StoredLogin, website: &str, username: &str) -> bool {
    use codebot_catalog::password::{VaultAutofill, VaultWebsite, website_matches_origin};
    item.username == username
        && same_scheme(&item.website, website)
        && website_matches_origin(&VaultWebsite { url: item.website.clone(), autofill: VaultAutofill::Anywhere }, website)
}

/// `typedLoginWebsite(website)`.
fn typed_login_website(website: &str) -> String {
    match website_url(website) {
        None => website.to_owned(),
        Some(url) if url.scheme() == "http" => url.origin().ascii_serialization(),
        Some(url) => url_host(&url),
    }
}

impl VaultService {
    /// `vaultItems.save(change, agent)`: `{ id, kind, name, created }`.
    pub async fn agent_save(&self, change: Value, agent_id: String, agent_name: Option<String>) -> Result<Value, ConnError> {
        let own_only = self.own_items_only(&agent_id);
        let outcome = Arc::new(Mutex::new(None));
        let seen = Arc::clone(&outcome);
        self.change(move |record| {
            let mut input = agent_save_input(&for_agent(record, &agent_id, own_only), &change)?;
            let created = input.item.id().is_none();
            input.scope = saved_for(input.scope, &agent_id, own_only, created);
            let (next, id) = put(record, &input, agent_name.as_deref())?;
            let mut named = item_name(&next, &id).ok_or_else(|| refuse("error.vault.itemMissing"))?;
            named["created"] = json!(created);
            *seen.lock().unwrap_or_else(PoisonError::into_inner) = Some(named);
            Ok(Change::Next(next))
        })
        .await?;
        let saved = outcome.lock().unwrap_or_else(PoisonError::into_inner).take();
        saved.ok_or_else(|| refuse("error.vault.itemMissing"))
    }

    pub fn agent_api_keys(&self, agent_id: &str) -> Vec<AgentApiKey> {
        if self.status() != VaultStatus::Ready {
            return Vec::new();
        }
        let allowed = for_agent(&self.store.read(), agent_id, self.own_items_only(agent_id)).api_keys;
        let (named, shared): (Vec<_>, Vec<_>) = allowed.into_iter().partition(|item| item.agents.is_some());
        let mut keys: Vec<AgentApiKey> = Vec::new();
        for item in named.into_iter().rev().chain(shared) {
            if !keys.iter().any(|key| key.name == item.name) {
                keys.push(AgentApiKey { own: only_for(item.agents.as_ref(), agent_id), name: item.name, value: item.key });
            }
        }
        keys
    }

    pub fn shared_api_keys(&self) -> Vec<AgentApiKey> {
        if self.status() != VaultStatus::Ready {
            return Vec::new();
        }
        let record = self.store.read();
        let shared = record.api_keys.iter().filter(|item| item.agents.is_none());
        shared.map(|item| AgentApiKey { name: item.name.clone(), value: item.key.clone(), own: false }).collect()
    }

    pub async fn agent_remove_api_key(&self, agent_id: String, name: String) -> Result<bool, ConnError> {
        let removed = Arc::new(Mutex::new(false));
        let seen = Arc::clone(&removed);
        self.change(move |record| {
            let own = record.api_keys.iter().find(|item| item.name == name && only_for(item.agents.as_ref(), &agent_id));
            let Some(own) = own else { return Ok(Change::Same) };
            *seen.lock().unwrap_or_else(PoisonError::into_inner) = true;
            Ok(Change::Next(without(record, &own.id)))
        })
        .await?;
        let removed = *removed.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(removed)
    }

    /// `vaultItems.delete(id, agentId)`: the deleted item, or `None` (no such item, or an API key).
    pub async fn agent_delete(&self, id: String, agent_id: String) -> Result<Option<Value>, ConnError> {
        let own_only = self.own_items_only(&agent_id);
        let outcome = Arc::new(Mutex::new(None));
        let seen = Arc::clone(&outcome);
        self.change(move |record| {
            let named = item_name(&for_agent(record, &agent_id, own_only), &id).filter(|named| kind_of(named) != "apiKey");
            let Some(named) = named else { return Ok(Change::Same) };
            *seen.lock().unwrap_or_else(PoisonError::into_inner) = Some(named);
            Ok(Change::Next(without(record, &id)))
        })
        .await?;
        let deleted = outcome.lock().unwrap_or_else(PoisonError::into_inner).take();
        Ok(deleted)
    }

    /// `vaultItems.approveCardFill(cardId, page, frames)`: the site is remembered for the card (no card number moves).
    pub async fn approve_card_fill(&self, card_id: String, page: String, frames: Vec<String>) -> Result<(), ConnError> {
        self.change(move |record| {
            let card = find(&record.cards, &card_id, |item| &item.id)?;
            let sites = card.fill_sites.clone().unwrap_or_default();
            let mut known = sites.iter().find(|entry| entry.page == page).map(|entry| entry.frames.clone()).unwrap_or_default();
            for frame in frames {
                if !known.contains(&frame) {
                    known.push(frame);
                }
            }
            let mut fill_sites: Vec<_> = sites.into_iter().filter(|entry| entry.page != page).collect();
            fill_sites.push(super::store::FillSite { page, frames: known });
            let excess = fill_sites.len().saturating_sub(super::inputs::VAULT_FILL_SITE_LIMIT);
            fill_sites.drain(..excess);
            let mut next = card.clone();
            next.fill_sites = Some(fill_sites);
            let mut record = record.clone();
            record.cards = replace_or_add(&record.cards, next, |item| &item.id);
            Ok(Change::Next(record))
        })
        .await
    }

    /// `vaultItems.saveLogin(login, agent)`: a typed password `{ origin, username, password }`.
    pub async fn agent_save_login(&self, login: Value, agent_id: String, agent_name: Option<String>) -> Result<Value, ConnError> {
        let own_only = self.own_items_only(&agent_id);
        let text_of = |name: &str| login.get(name).and_then(Value::as_str).unwrap_or_default().to_owned();
        let (origin, username, password) = (text_of("origin"), text_of("username"), text_of("password"));
        let website = vault_website(&origin).filter(|_| js_len(&username) <= VAULT_TEXT_LIMIT).ok_or_else(|| refuse("error.vault.websiteInvalid"))?;
        if js_trim(&password).is_empty() || js_len(&password) > VAULT_PASSWORD_LIMIT {
            return Err(refuse("error.vault.passwordRequired"));
        }
        let username = js_trim(&username).to_owned();
        let outcome = Arc::new(Mutex::new(None));
        let seen = Arc::clone(&outcome);
        self.change(move |record| {
            let matches = |item: &StoredLogin| same_origin_login(item, &website, &username);
            let usable: Vec<&StoredLogin> = record.logins.iter().filter(|item| allows_agent(item.agents.as_ref(), &agent_id, own_only) && matches(item)).collect();
            let existing = usable
                .iter()
                .find(|item| login_host(&item.website) == login_host(&website))
                .or_else(|| usable.iter().find(|item| item.password == password))
                .copied();
            let hidden = existing.is_none() && record.logins.iter().any(|item| !allows_agent(item.agents.as_ref(), &agent_id, own_only) && matches(item));
            let result = |stored: &StoredLogin, created: bool, changed: bool| {
                json!({ "id": stored.id, "kind": "login", "name": login_title(&stored.website), "created": created, "changed": changed })
            };
            if let Some(existing) = existing.filter(|item| item.password == password) {
                *seen.lock().unwrap_or_else(PoisonError::into_inner) = Some(result(existing, false, false));
                return Ok(Change::Same);
            }
            let stored = match existing {
                Some(existing) => StoredLogin { password: password.clone(), ..existing.clone() },
                None => StoredLogin {
                    id: uuid(),
                    website: typed_login_website(&website),
                    username: username.clone(),
                    password: password.clone(),
                    notes: String::new(),
                    two_step_key: None,
                    added_by: agent_name.clone(),
                    agents: (hidden || own_only).then(|| vec![agent_id.clone()]),
                },
            };
            *seen.lock().unwrap_or_else(PoisonError::into_inner) = Some(result(&stored, existing.is_none(), true));
            let mut next = record.clone();
            next.logins = replace_or_add(&record.logins, stored, |item| &item.id);
            Ok(Change::Next(next))
        })
        .await?;
        let saved = outcome.lock().unwrap_or_else(PoisonError::into_inner).take();
        saved.ok_or_else(|| refuse("error.vault.itemMissing"))
    }

    /// `vaultItems.saveApiKey(apiKey, agent, only)`: `{ id, kind, name, created }`.
    pub async fn agent_save_api_key(&self, api_key: Value, agent_id: String, agent_name: Option<String>, only: bool) -> Result<Value, ConnError> {
        let own_only = self.own_items_only(&agent_id);
        let only = only || own_only;
        let text_of = move |name: &str| api_key.get(name).and_then(Value::as_str).map(str::to_owned);
        let name = text_of("name").unwrap_or_default();
        let outcome = Arc::new(Mutex::new(None));
        let seen = Arc::clone(&outcome);
        self.change(move |record| {
            let existing = record
                .api_keys
                .iter()
                .filter(|item| item.name == name)
                .find(|item| if only { only_for(item.agents.as_ref(), &agent_id) } else { item.agents.is_none() })
                .cloned();
            let api_keys: Vec<StoredApiKey> = record
                .api_keys
                .iter()
                .filter_map(|item| {
                    let keep = item.name != name || Some(&item.id) == existing.as_ref().map(|found| &found.id) || !item.agents.as_ref().is_some_and(|list| list.contains(&agent_id));
                    if keep {
                        return Some(item.clone());
                    }
                    let agents: Vec<String> = item.agents.iter().flatten().filter(|id| **id != agent_id).cloned().collect();
                    (!agents.is_empty()).then(|| StoredApiKey { agents: Some(agents), ..item.clone() })
                })
                .collect();
            let base = VaultRecord { api_keys, ..record.clone() };
            let notes = text_of("notes").or_else(|| existing.as_ref().map(|item| item.notes.clone())).unwrap_or_default();
            let input = decode_save_input(&json!({
                "kind": "apiKey",
                "id": existing.as_ref().map(|item| item.id.clone()),
                "name": name,
                "notes": notes,
                "key": text_of("key"),
                "agents": only.then(|| vec![agent_id.clone()]),
            }))?;
            let (next, id) = put(&base, &input, agent_name.as_deref())?;
            let mut named = item_name(&next, &id).ok_or_else(|| refuse("error.vault.itemMissing"))?;
            named["created"] = json!(existing.is_none());
            *seen.lock().unwrap_or_else(PoisonError::into_inner) = Some(named);
            Ok(Change::Next(next))
        })
        .await?;
        let saved = outcome.lock().unwrap_or_else(PoisonError::into_inner).take();
        saved.ok_or_else(|| refuse("error.vault.itemMissing"))
    }

    /// `vaultItems.addEntered(item, agent)`: an item that the user typed into a form, for every agent.
    pub async fn agent_add_entered(&self, item: Value, agent_id: String, agent_name: Option<String>) -> Result<Value, ConnError> {
        let own_only = self.own_items_only(&agent_id);
        let mut input = decode_save_input(&item)?;
        input.scope = saved_for(SaveScope::Everyone, &agent_id, own_only, true);
        let outcome = Arc::new(Mutex::new(None));
        let seen = Arc::clone(&outcome);
        self.change(move |record| {
            let (next, id) = put_new(record, &input, &|login| allows_agent(login.agents.as_ref(), &agent_id, own_only), agent_name.as_deref())?;
            *seen.lock().unwrap_or_else(PoisonError::into_inner) = item_name(&next, &id);
            Ok(Change::Next(next))
        })
        .await?;
        let saved = outcome.lock().unwrap_or_else(PoisonError::into_inner).take();
        saved.ok_or_else(|| refuse("error.vault.itemMissing"))
    }
}
