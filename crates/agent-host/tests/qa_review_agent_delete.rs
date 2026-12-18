//! REVIEW-PORT checks of the agent delete against Electron's `AgentRemoval.deleteData`
//! (`src/backend/agent/agent-removal.ts`), RP-020 in `69bec9a41:docs/rust-migration/status/review-port.md`. Each test works in its
//! own temp folder: no Keychain, no network, no real user data. Run with
//! `$OBC/tools/heavy.sh cargo test --offline -p codebot-agent-host --test qa_review_agent_delete -- --include-ignored`.
use codebot_agent_host::lifecycle::removal;
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use std::sync::Arc;

const AGENT: &str = "agent-22222222-2222-4222-8222-222222222222";

/// `AgentApiKeys.removeAgent` (`src/backend/agent-api-keys.ts:156`) removes `<userData>/agent-api-keys/<id>` (the
/// saved key files) and `<userData>/agent-api-keys/.vault/<id>` when the agent is deleted (`agent-removal.ts:246`).
/// Fixed by AGENT-STORE in `c9c0ebd6a`; this test now guards it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rp020_a_deleted_agent_leaves_no_api_key_files() {
    let folder = tempfile::tempdir().unwrap();
    let user_data = folder.path().join("userData");
    let host = AgentHost::new(AgentHostConfig {
        user_data: user_data.clone(),
        home: folder.path().join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services: AppServices::not_ready(),
    });
    host.store().unwrap().get_or_create(AGENT, Some("Ada"), None).await.unwrap();
    let keys = user_data.join("agent-api-keys");
    let plain = keys.join(AGENT);
    let vault = keys.join(".vault").join(AGENT);
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::write(plain.join("OPENAI_API_KEY"), "qa-review-agent-key-5Rt").unwrap();
    std::fs::write(vault.join(".codebot-keys"), "OPENAI_API_KEY\n").unwrap();

    host.run(|host| async move { removal::delete_agent(&host, AGENT).await }).await.unwrap().unwrap();

    assert!(!host.store().unwrap().has(AGENT));
    let left: Vec<_> = [&plain, &vault].into_iter().filter(|path| path.exists()).collect();
    assert!(left.is_empty(), "the deleted agent's API key folders stay on disk: {left:?}");
}
