//! The writes of an agent to the Vault (`vaultItems` of the TS app).
use codebot_connectors::cipher::SecretCipher;
use codebot_connectors::events::Events;
use codebot_connectors::vault::service::VaultService;
use codebot_connectors::vault::store::VaultStore;
use codebot_services::ServiceError;
use serde_json::json;
use std::sync::Arc;

struct Plain;

impl SecretCipher for Plain {
    fn can_persist(&self) -> bool {
        true
    }
    fn encrypt(&self, plain: &str) -> Result<Vec<u8>, ServiceError> {
        Ok(plain.as_bytes().to_vec())
    }
    fn decrypt(&self, sealed: &[u8]) -> Result<String, ServiceError> {
        Ok(String::from_utf8_lossy(sealed).into_owned())
    }
}

fn open(folder: &std::path::Path) -> Arc<VaultService> {
    let cipher: Arc<dyn SecretCipher> = Arc::new(Plain);
    let vault = VaultService::new(VaultStore::new(folder.join("vault.json"), cipher.clone()), cipher, Arc::new(Events::recording()));
    vault.load();
    vault
}

#[tokio::test]
async fn an_agent_saves_a_login_a_two_step_key_and_deletes_it() {
    let folder = tempfile::tempdir().unwrap();
    let vault = open(folder.path());
    let saved = vault
        .agent_save_login(json!({ "origin": "https://example.com", "username": "ada", "password": "pw1" }), "a1".into(), Some("Bot".into()))
        .await
        .unwrap();
    assert_eq!(saved["created"], true);
    assert_eq!(saved["name"], "example.com");
    let id = saved["id"].as_str().unwrap().to_string();
    // The same password again changes nothing.
    let again = vault
        .agent_save_login(json!({ "origin": "https://example.com", "username": "ada", "password": "pw1" }), "a1".into(), None)
        .await
        .unwrap();
    assert_eq!(again["changed"], false);
    // The 2FA key goes to the saved login.
    let keyed = vault
        .agent_save(json!({ "kind": "login", "id": id, "twoStepKey": "JBSWY3DPEHPK3PXP" }), "a1".into(), None)
        .await
        .unwrap();
    assert_eq!(keyed["created"], false);
    assert_eq!(vault.record().logins[0].two_step_key.as_deref(), Some("JBSWY3DPEHPK3PXP"));
    assert_eq!(vault.record().logins[0].added_by.as_deref(), Some("Bot"));
    // Another agent cannot delete a login that is only for the first agent.
    assert!(vault.agent_delete("nope".into(), "a1".into()).await.unwrap().is_none());
    let deleted = vault.agent_delete(id, "a1".into()).await.unwrap().unwrap();
    assert_eq!(deleted["kind"], "login");
    assert!(vault.record().logins.is_empty());
}

#[tokio::test]
async fn an_agent_key_is_saved_for_the_agent_only() {
    let folder = tempfile::tempdir().unwrap();
    let vault = open(folder.path());
    let saved = vault.agent_save_api_key(json!({ "name": "TOKEN", "key": "secret-value" }), "a1".into(), None, true).await.unwrap();
    assert_eq!(saved["created"], true);
    assert_eq!(vault.record().api_keys[0].agents.as_deref(), Some(&["a1".to_string()][..]));
    // An agent key cannot be deleted through `delete_vault_item`.
    assert!(vault.agent_delete(saved["id"].as_str().unwrap().into(), "a1".into()).await.unwrap().is_none());
}

#[tokio::test]
async fn the_agent_of_a_member_uses_only_the_items_that_name_it() {
    let folder = tempfile::tempdir().unwrap();
    let vault = open(folder.path());
    let login = |password: &str| json!({ "origin": "https://example.com", "username": "ada", "password": password });
    let shared = vault.agent_save_login(login("owner"), "a1".into(), None).await.unwrap()["id"].as_str().unwrap().to_string();
    vault.set_own_items_only(Arc::new(|agent| agent == "m1"));
    assert!(vault.agent_delete(shared.clone(), "m1".into()).await.unwrap().is_none());
    assert!(vault.agent_save(json!({ "kind": "login", "id": shared, "password": "changed" }), "m1".into(), None).await.is_err());
    let own = vault.agent_save_login(login("member"), "m1".into(), None).await.unwrap();
    assert_eq!(own["created"], true);
    let key = json!({ "name": "TOKEN", "key": "secret-value" });
    vault.agent_save_api_key(key, "m1".into(), None, false).await.unwrap();
    let record = vault.record();
    let agents: Vec<_> = record.logins.iter().map(|login| (login.password.as_str(), login.agents.clone())).collect();
    assert_eq!(agents, [("owner", None), ("member", Some(vec!["m1".to_string()]))]);
    assert_eq!(record.api_keys[0].agents, Some(vec!["m1".to_string()]));
    assert!(vault.agent_delete(own["id"].as_str().unwrap().into(), "m1".into()).await.unwrap().is_some());
}
