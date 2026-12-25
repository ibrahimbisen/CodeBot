//! The Vault and the password managers for the agents (`vaultItems` and `passwordVault` of the TS `AgentService`:
//! `src/main/vault-service.ts` `items` and `logins`, `src/backend/password-vault-router.ts`). The agent host reads them
//! through [`AgentVault`]. A saved login goes into the page through the secure input of the browser: the agent sees the
//! list of logins (id, title, user name) and never a password.
//!
//! Sources and the prefix of their login ids, as the TS router has them: 1Password (none), Bitwarden `bitwarden:`,
//! Proton Pass `proton:` and the CodeBot Vault `codebot:`.
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use codebot_agent_host::AgentHost;
use codebot_agent_host::attention::vault::{AgentVault, VaultKey};
use codebot_agent_host::engine_routes::thread_ports::set_option_source;
use codebot_agent_host::member_rules::MemberRules as _;
use codebot_catalog::password::{VaultAutofill, VaultWebsite, website_matches_origin};
use codebot_connectors::Connectors;
use codebot_connectors::vault::service::{AgentApiKey, VaultStatus, card_brand};
use codebot_connectors::vault::store::StoredLogin;
use codebot_connectors::vault::totp::{parse_two_step_key, two_step_code};
use codebot_runtime::attention_approvals::registry::PortError;
use codebot_runtime::tools::net::BoxFuture;
use serde_json::{Value, json};

use crate::channels::Context;

const BITWARDEN: &str = "bitwarden:";
const PROTON: &str = "proton:";
const VAULT: &str = "codebot:";
/// The wait for a secret of a password manager (a CLI or a service) that an agent thread makes. The registry step
/// holds the agent thread and the registry while it waits, so the wait is short.
const MANAGER_WAIT: Duration = Duration::from_secs(20);
/// The wait for the logins of a password manager. A late answer goes into a cache for the next call.
const LOGINS_WAIT: Duration = Duration::from_secs(5);
/// How long a cached list of logins stays good.
const LOGINS_CACHE: Duration = Duration::from_secs(60);
/// The wait for a write to the Vault file.
const WRITE_WAIT: Duration = Duration::from_secs(30);

type LoginsCache = Mutex<HashMap<(&'static str, String), (Instant, Option<Vec<Value>>)>>;

/// Gives the agent host the Vault and the password managers of the app.
pub fn connect(host: &Arc<AgentHost>, context: &Context) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        tracing::warn!("The Vault is not given to the agents: no runtime.");
        return;
    };
    let vault = Arc::new(open(context, runtime));
    let managers = Arc::clone(&vault);
    set_option_source(host, "passwordVaultConnected", Arc::new(move |_| json!(managers.password_connected())));
    let items = Arc::clone(&vault);
    set_option_source(host, "vaultItems", Arc::new(move |args| {
        vault_items(items.as_ref(), args.first().and_then(Value::as_str).unwrap_or_default())
    }));
    host.attention().set_vault(Some(Arc::clone(&vault) as Arc<dyn AgentVault>));
    let weak = Arc::downgrade(host);
    vault.connectors.vault().set_change_hook(Arc::new(move || {
        if let Some(host) = weak.upgrade() {
            codebot_agent_host::tools::api_keys::sync_vault_later(&host);
        }
    }));
}

fn vault_items(vault: &dyn AgentVault, agent_id: &str) -> Value {
    let items = vault.list_for_agent(agent_id).unwrap_or_default();
    let has = |kind: &str| items[kind].as_array().is_some_and(|list| !list.is_empty());
    json!({ "available": vault.ready(), "cards": has("cards"), "contacts": has("contacts") })
}

fn vault_key(key: AgentApiKey) -> VaultKey {
    VaultKey { name: key.name, value: key.value, own: key.own }
}

fn open(context: &Context, runtime: tokio::runtime::Handle) -> AppVault {
    let connectors = crate::channels::vault::connectors(context);
    let rules = crate::member_rules::member_rules(context);
    connectors.vault().set_own_items_only(Arc::new(move |agent_id| rules.member_of_agent(agent_id).is_some()));
    AppVault { connectors, runtime, logins: Arc::default() }
}

#[cfg(test)]
pub(crate) fn for_test(context: &Context) -> Arc<dyn AgentVault> {
    Arc::new(open(context, tokio::runtime::Handle::current()))
}

struct AppVault {
    connectors: Arc<Connectors>,
    runtime: tokio::runtime::Handle,
    /// The logins that a password manager listed for a page, kept for a short time (see [`LOGINS_WAIT`]).
    logins: Arc<LoginsCache>,
}

/// `vaultItemAllows(item, agentId)`; no agent id: only the items for every agent (`#allows`).
fn allows(agents: &Option<Vec<String>>, agent_id: Option<&str>, own_only: bool) -> bool {
    match (agents, agent_id) {
        (None, _) => !own_only,
        (Some(_), None) => false,
        (Some(list), Some(agent)) => list.iter().any(|id| id == agent),
    }
}

/// `{ id, name? }` of a Vault agent.
fn agent_of(agent: &Value) -> (String, Option<String>) {
    let text = |key: &str| agent.get(key).and_then(Value::as_str).map(str::to_owned);
    (text("id").unwrap_or_default(), text("name"))
}

fn matches_page(login: &StoredLogin, origin: &str) -> bool {
    website_matches_origin(&VaultWebsite { url: login.website.clone(), autofill: VaultAutofill::Anywhere }, origin)
}

fn title_of(website: &str) -> String {
    codebot_catalog::password::website_url(website)
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| website.to_owned())
}

fn with_prefix(prefix: &str, logins: Vec<Value>) -> Vec<Value> {
    logins
        .into_iter()
        .map(|mut login| {
            if let Some(id) = login.get("id").and_then(Value::as_str).map(str::to_owned) {
                login["id"] = json!(format!("{prefix}{id}"));
            }
            login
        })
        .collect()
}

impl AppVault {
    fn own_only(&self, agent_id: Option<&str>) -> bool {
        agent_id.is_some_and(|agent| self.connectors.vault().own_items_only(agent))
    }

    fn full_login_id<'a>(&self, login_id: &'a str) -> Cow<'a, str> {
        let vault = self.connectors.vault();
        let known = !login_id.contains(':')
            && vault.status() == VaultStatus::Ready
            && vault.record().logins.iter().any(|login| login.id == login_id);
        if known { Cow::Owned(format!("{VAULT}{login_id}")) } else { Cow::Borrowed(login_id) }
    }

    /// Runs the future on the app's runtime and waits for it here (the registry ports are not async).
    fn wait<T: Send + 'static>(&self, work: impl std::future::Future<Output = T> + Send + 'static) -> Result<T, String> {
        self.wait_for(MANAGER_WAIT, work)
    }

    fn wait_for<T: Send + 'static>(&self, limit: Duration, work: impl std::future::Future<Output = T> + Send + 'static) -> Result<T, String> {
        let (sender, receiver) = std::sync::mpsc::channel();
        self.runtime.spawn(async move {
            let _ = sender.send(work.await);
        });
        receiver.recv_timeout(limit).map_err(|_| "The password manager did not answer.".to_string())
    }

    /// A write to the Vault. The error is the text that the agent sees.
    fn write<T: Send + 'static>(&self, work: impl std::future::Future<Output = Result<T, codebot_connectors::error::ConnError>> + Send + 'static) -> Result<T, PortError> {
        self.wait_for(WRITE_WAIT, work).map_err(|_| PortError::plain("The Vault did not answer.")).and_then(|done| done.map_err(|error| PortError::plain(error.message)))
    }

    /// The logins of a password manager for a page. The agent thread waits [`LOGINS_WAIT`] at most. A late answer is kept,
    /// so that the next call has it.
    fn listed_logins(
        &self,
        source: &'static str,
        origin: &str,
        work: impl std::future::Future<Output = Result<Option<Vec<Value>>, String>> + Send + 'static,
    ) -> Result<Option<Vec<Value>>, String> {
        let key = (source, origin.to_string());
        if let Some((at, listed)) = self.logins.lock().unwrap_or_else(PoisonError::into_inner).get(&key)
            && at.elapsed() < LOGINS_CACHE
        {
            return Ok(listed.clone());
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        let cache = Arc::clone(&self.logins);
        self.runtime.spawn(async move {
            let listed = work.await;
            if let Ok(listed) = &listed {
                cache.lock().unwrap_or_else(PoisonError::into_inner).insert(key, (Instant::now(), listed.clone()));
            }
            let _ = sender.send(listed);
        });
        receiver.recv_timeout(LOGINS_WAIT).unwrap_or_else(|_| Err("The password manager is still answering. Try again in a moment.".to_string()))
    }

    fn vault_logins(&self, origin: &str, agent_id: Option<&str>) -> Option<Vec<Value>> {
        let vault = self.connectors.vault();
        if vault.status() != VaultStatus::Ready {
            return None;
        }
        let record = vault.record();
        let own_only = self.own_only(agent_id);
        Some(
            record
                .logins
                .iter()
                .filter(|login| allows(&login.agents, agent_id, own_only) && matches_page(login, origin))
                .map(|login| {
                    json!({
                        "id": login.id,
                        "title": title_of(&login.website),
                        "username": if login.username.is_empty() { Value::Null } else { json!(login.username) },
                        "hasOneTimePassword": login.two_step_key.as_deref().is_some_and(|key| !key.is_empty()),
                    })
                })
                .collect(),
        )
    }
}

impl AgentVault for AppVault {
    fn ready(&self) -> bool {
        self.connectors.vault().status() == VaultStatus::Ready
    }

    fn status(&self) -> String {
        self.connectors.vault().status().name().to_string()
    }

    fn list_for_agent(&self, agent_id: &str) -> Result<Value, String> {
        let vault = self.connectors.vault();
        if vault.status() != VaultStatus::Ready {
            return Ok(json!({ "logins": [], "cards": [], "contacts": [] }));
        }
        let record = vault.record();
        let agent = Some(agent_id);
        let own_only = self.own_only(agent);
        let origin = |added_by: &Option<String>, object: &mut Value| {
            if let Some(name) = added_by {
                object["addedBy"] = json!(name);
            }
        };
        let logins: Vec<Value> = record
            .logins
            .iter()
            .filter(|login| allows(&login.agents, agent, own_only))
            .map(|login| {
                let mut item = json!({
                    "id": login.id,
                    "website": login.website,
                    "username": login.username,
                    "hasTwoStepKey": login.two_step_key.as_deref().is_some_and(|key| !key.is_empty()),
                });
                origin(&login.added_by, &mut item);
                item
            })
            .collect();
        let cards: Vec<Value> = record
            .cards
            .iter()
            .filter(|card| allows(&card.agents, agent, own_only))
            .map(|card| {
                let last4: String = card.number.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
                let mut item = json!({
                    "id": card.id,
                    "label": card.label,
                    "nameOnCard": card.name_on_card,
                    "brand": card_brand(&card.number),
                    "last4": last4,
                    "expiry": format!("{:02}/{}", card.exp_month as u32, card.exp_year as u32),
                    "hasSecurityCode": !card.security_code.is_empty(),
                    "billingContactId": card.billing_contact_id,
                });
                origin(&card.added_by, &mut item);
                item
            })
            .collect();
        let contacts: Vec<Value> = record
            .contacts
            .iter()
            .filter(|contact| allows(&contact.agents, agent, own_only))
            .filter_map(|contact| {
                let mut item = serde_json::to_value(contact).ok()?;
                item.as_object_mut()?.remove("agents");
                Some(item)
            })
            .collect();
        Ok(json!({ "logins": logins, "cards": cards, "contacts": contacts }))
    }

    fn password_connected(&self) -> bool {
        let vault = self.connectors.vault();
        self.connectors.onepassword().connected()
            || self.connectors.bitwarden().connected()
            || self.connectors.password_managers().proton().connected()
            || (vault.status() == VaultStatus::Ready && !vault.record().logins.is_empty())
    }

    fn logins_for(&self, origin: &str, agent_id: Option<&str>) -> Result<Option<Vec<Value>>, PortError> {
        let mut found: Vec<Value> = Vec::new();
        let mut unreadable: Vec<String> = Vec::new();
        let mut any = false;
        let mut take = |name: &str, prefix: &str, listed: Result<Option<Vec<Value>>, String>| match listed {
            Err(error) => {
                tracing::warn!(source = name, error = %error, "Unable to list the logins of a password source.");
                unreadable.push(name.to_string());
            }
            Ok(None) => {}
            Ok(Some(list)) => {
                any = true;
                found.extend(with_prefix(prefix, list));
            }
        };
        if self.own_only(agent_id) {
            return Ok(self.vault_logins(origin, agent_id).map(|logins| with_prefix(VAULT, logins)));
        }
        let onepassword = Arc::clone(self.connectors.onepassword());
        let page = origin.to_string();
        take("1Password", "", self.listed_logins("1Password", origin, async move { onepassword.logins_for(&page).await.map_err(|e| e.message) }));
        let bitwarden = self.connectors.bitwarden().host().logins_for(origin).map_err(|error| error.text()).map(|listed| {
            listed.map(|logins| {
                logins
                    .iter()
                    .map(|login| json!({ "id": login.id, "title": login.title, "username": login.username, "hasOneTimePassword": login.has_one_time_password }))
                    .collect()
            })
        });
        take("Bitwarden", BITWARDEN, bitwarden);
        let proton = Arc::clone(self.connectors.password_managers().proton());
        let page = origin.to_string();
        take("Proton Pass", PROTON, self.listed_logins("Proton Pass", origin, async move { proton.logins_for(&page).await.map_err(|e| e.message) }));
        take("the CodeBot Vault", VAULT, Ok(self.vault_logins(origin, agent_id)));
        if !unreadable.is_empty() {
            return Err(PortError {
                message: format!("Unreadable password sources: {}.", unreadable.join(", ")),
                plain: true,
                sources: Some(unreadable),
                logins: Some(Box::new(json!(found))),
            });
        }
        Ok(any.then_some(found))
    }

    fn secret_for(&self, login_id: &str, origin: &str, kind: &str, agent_id: Option<&str>) -> Result<Option<String>, PortError> {
        let failed = |message: String| PortError { message, plain: true, sources: None, logins: None };
        let own_only = self.own_only(agent_id);
        let login_id = self.full_login_id(login_id);
        let login_id = login_id.as_ref();
        if own_only && !login_id.starts_with(VAULT) {
            return Ok(None);
        }
        if let Some(id) = login_id.strip_prefix(VAULT) {
            let vault = self.connectors.vault();
            if vault.status() != VaultStatus::Ready {
                return Ok(None);
            }
            let record = vault.record();
            let Some(login) = record.logins.iter().find(|item| item.id == id) else { return Ok(None) };
            if !allows(&login.agents, agent_id, own_only) || !matches_page(login, origin) {
                return Ok(None);
            }
            if kind == "password" {
                return Ok(Some(login.password.clone()).filter(|password| !password.is_empty()));
            }
            let key = login.two_step_key.as_deref().filter(|key| !key.is_empty()).and_then(parse_two_step_key);
            return Ok(key.map(|key| two_step_code(&key, codebot_connectors::serde_js::now_ms())));
        }
        if let Some(id) = login_id.strip_prefix(BITWARDEN) {
            return self.connectors.bitwarden().host().secret_for(id, origin, kind).map_err(|error| failed(error.text()));
        }
        if let Some(id) = login_id.strip_prefix(PROTON) {
            let proton = Arc::clone(self.connectors.password_managers().proton());
            let (id, page, kind) = (id.to_string(), origin.to_string(), kind.to_string());
            return self
                .wait(async move { proton.secret_for(&id, &page, &kind).await.map_err(|e| e.message) })
                .and_then(|secret| secret)
                .map_err(failed);
        }
        let onepassword = Arc::clone(self.connectors.onepassword());
        let (id, page, kind) = (login_id.to_string(), origin.to_string(), kind.to_string());
        self.wait(async move { onepassword.secret_for(&id, &page, &kind).await.map_err(|e| e.message) }).and_then(|secret| secret).map_err(failed)
    }

    fn save(&self, change: &Value, agent: &Value) -> Result<Value, PortError> {
        let (id, name) = agent_of(agent);
        let vault = Arc::clone(self.connectors.vault());
        let change = change.clone();
        self.write(async move { vault.agent_save(change, id, name).await })
    }

    fn save_login(&self, login: &Value, agent: &Value) -> Result<Value, PortError> {
        let (id, name) = agent_of(agent);
        let vault = Arc::clone(self.connectors.vault());
        let login = login.clone();
        self.write(async move { vault.agent_save_login(login, id, name).await })
    }

    fn save_api_key(&self, api_key: &Value, agent: &Value, only: bool) -> Result<Value, PortError> {
        let (id, name) = agent_of(agent);
        let vault = Arc::clone(self.connectors.vault());
        let api_key = api_key.clone();
        self.write(async move { vault.agent_save_api_key(api_key, id, name, only).await })
    }

    fn api_keys(&self, agent_id: &str) -> Vec<VaultKey> {
        self.connectors.vault().agent_api_keys(agent_id).into_iter().map(vault_key).collect()
    }

    fn shared_api_keys(&self) -> Vec<VaultKey> {
        self.connectors.vault().shared_api_keys().into_iter().map(vault_key).collect()
    }

    fn remove_api_key(&self, agent_id: &str, name: &str) -> Result<bool, PortError> {
        let vault = Arc::clone(self.connectors.vault());
        let (agent_id, name) = (agent_id.to_string(), name.to_string());
        self.write(async move { vault.agent_remove_api_key(agent_id, name).await })
    }

    fn add_entered(&self, item: &Value, agent: &Value) -> Result<Value, PortError> {
        let (id, name) = agent_of(agent);
        let vault = Arc::clone(self.connectors.vault());
        let item = item.clone();
        self.write(async move { vault.agent_add_entered(item, id, name).await })
    }

    fn delete(&self, id: &str, agent_id: &str) -> Result<Option<Value>, PortError> {
        let vault = Arc::clone(self.connectors.vault());
        let (id, agent_id) = (id.to_string(), agent_id.to_string());
        self.write(async move { vault.agent_delete(id, agent_id).await })
    }

    fn card_secret(&self, card_id: &str, agent_id: &str) -> Option<Value> {
        let vault = self.connectors.vault();
        if vault.status() != VaultStatus::Ready {
            return None;
        }
        let own_only = self.own_only(Some(agent_id));
        let record = vault.record();
        let card = record.cards.iter().find(|card| card.id == card_id && allows(&card.agents, Some(agent_id), own_only))?;
        Some(json!({
            "number": card.number,
            "securityCode": card.security_code,
            "expMonth": card.exp_month as u32,
            "expYear": card.exp_year as u32,
            "nameOnCard": card.name_on_card,
        }))
    }

    fn card_fill_approved(&self, card_id: &str, page: &str, frames: &[String]) -> bool {
        let vault = self.connectors.vault();
        if vault.status() != VaultStatus::Ready {
            return false;
        }
        let record = vault.record();
        let sites = record.cards.iter().find(|card| card.id == card_id).and_then(|card| card.fill_sites.as_ref());
        let site = sites.and_then(|sites| sites.iter().find(|site| site.page == page));
        site.is_some_and(|site| frames.iter().all(|frame| site.frames.contains(frame)))
    }

    fn approve_card_fill(&self, card_id: &str, page: &str, frames: &[String]) -> Result<(), PortError> {
        let vault = Arc::clone(self.connectors.vault());
        let (card_id, page, frames) = (card_id.to_string(), page.to_string(), frames.to_vec());
        self.write(async move { vault.approve_card_fill(card_id, page, frames).await })
    }

    fn reload(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let vault = Arc::clone(self.connectors.vault());
            vault.reload().await;
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login(website: &str, agents: Option<Vec<&str>>) -> StoredLogin {
        StoredLogin {
            id: "l1".into(),
            website: website.into(),
            username: "me".into(),
            password: "pw".into(),
            notes: String::new(),
            two_step_key: None,
            added_by: None,
            agents: agents.map(|list| list.into_iter().map(String::from).collect()),
        }
    }

    #[test]
    fn an_item_for_some_agents_is_for_those_agents_only() {
        assert!(allows(&None, Some("a"), false));
        assert!(allows(&None, None, false));
        assert!(allows(&Some(vec!["a".into()]), Some("a"), false));
        assert!(!allows(&Some(vec!["a".into()]), Some("b"), false));
        assert!(!allows(&Some(vec!["a".into()]), None, false));
    }

    #[test]
    fn a_login_matches_its_site_and_not_another() {
        let saved = login("example.com", None);
        assert!(matches_page(&saved, "https://www.example.com/sign-in"));
        assert!(!matches_page(&saved, "https://evil.test/"));
        assert_eq!(title_of("https://example.com/x"), "example.com");
    }

    #[test]
    fn ids_get_the_prefix_of_their_source() {
        let listed = with_prefix(VAULT, vec![json!({ "id": "7", "title": "t" })]);
        assert_eq!(listed[0]["id"], "codebot:7");
    }
}
