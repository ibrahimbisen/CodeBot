//! The Vault and the password managers for the agents (`vaultItems` and `passwordVault` of the TS `AgentService`:
//! `src/main/vault-service.ts` `items` and `logins`, `src/backend/password-vault-router.ts`). The agent host reads them
//! through [`AgentVault`]. A saved login goes into the page through the secure input of the browser: the agent sees the
//! list of logins (id, title, user name) and never a password.
//!
//! Sources and the prefix of their login ids, as the TS router has them: 1Password (none), Bitwarden `bitwarden:`,
//! Proton Pass `proton:` and the CodeBot Vault `codebot:`.
use std::sync::Arc;
use std::time::Duration;

use codebot_agent_host::AgentHost;
use codebot_agent_host::attention::vault::AgentVault;
use codebot_catalog::password::{VaultAutofill, VaultWebsite, website_matches_origin};
use codebot_connectors::Connectors;
use codebot_connectors::vault::service::{VaultStatus, card_brand};
use codebot_connectors::vault::store::StoredLogin;
use codebot_connectors::vault::totp::{parse_two_step_key, two_step_code};
use codebot_runtime::attention_approvals::registry::PortError;
use codebot_runtime::tools::net::BoxFuture;
use serde_json::{Value, json};

use crate::channels::Context;

const BITWARDEN: &str = "bitwarden:";
const PROTON: &str = "proton:";
const VAULT: &str = "codebot:";
/// The wait for a password manager (a CLI or a service) that an agent thread makes.
const MANAGER_WAIT: Duration = Duration::from_secs(45);

/// Gives the agent host the Vault and the password managers of the app.
pub fn connect(host: &AgentHost, context: &Context) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        tracing::warn!("The Vault is not given to the agents: no runtime.");
        return;
    };
    let connectors = crate::channels::vault::connectors(context);
    host.attention().set_vault(Some(Arc::new(AppVault { connectors, runtime })));
}

struct AppVault {
    connectors: Arc<Connectors>,
    runtime: tokio::runtime::Handle,
}

/// `vaultItemAllows(item, agentId)`; no agent id: only the items for every agent (`#allows`).
fn allows(agents: &Option<Vec<String>>, agent_id: Option<&str>) -> bool {
    match (agents, agent_id) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(list), Some(agent)) => list.iter().any(|id| id == agent),
    }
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
    /// Runs the future on the app's runtime and waits for it here (the registry ports are not async).
    fn wait<T: Send + 'static>(&self, work: impl std::future::Future<Output = T> + Send + 'static) -> Result<T, String> {
        let (sender, receiver) = std::sync::mpsc::channel();
        self.runtime.spawn(async move {
            let _ = sender.send(work.await);
        });
        receiver.recv_timeout(MANAGER_WAIT).map_err(|_| "The password manager did not answer.".to_string())
    }

    fn vault_logins(&self, origin: &str, agent_id: Option<&str>) -> Option<Vec<Value>> {
        let vault = self.connectors.vault();
        if vault.status() != VaultStatus::Ready {
            return None;
        }
        let record = vault.record();
        Some(
            record
                .logins
                .iter()
                .filter(|login| allows(&login.agents, agent_id) && matches_page(login, origin))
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
        let origin = |added_by: &Option<String>, object: &mut Value| {
            if let Some(name) = added_by {
                object["addedBy"] = json!(name);
            }
        };
        let logins: Vec<Value> = record
            .logins
            .iter()
            .filter(|login| allows(&login.agents, agent))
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
            .filter(|card| allows(&card.agents, agent))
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
            .filter(|contact| allows(&contact.agents, agent))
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
        let onepassword = Arc::clone(self.connectors.onepassword());
        let page = origin.to_string();
        take("1Password", "", self.wait(async move { onepassword.logins_for(&page).await.map_err(|e| e.message) }).and_then(|listed| listed));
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
        take("Proton Pass", PROTON, self.wait(async move { proton.logins_for(&page).await.map_err(|e| e.message) }).and_then(|listed| listed));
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
        if let Some(id) = login_id.strip_prefix(VAULT) {
            let vault = self.connectors.vault();
            if vault.status() != VaultStatus::Ready {
                return Ok(None);
            }
            let record = vault.record();
            let Some(login) = record.logins.iter().find(|item| item.id == id) else { return Ok(None) };
            if !allows(&login.agents, agent_id) || !matches_page(login, origin) {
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
        assert!(allows(&None, Some("a")));
        assert!(allows(&None, None));
        assert!(allows(&Some(vec!["a".into()]), Some("a")));
        assert!(!allows(&Some(vec!["a".into()]), Some("b")));
        assert!(!allows(&Some(vec!["a".into()]), None));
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
