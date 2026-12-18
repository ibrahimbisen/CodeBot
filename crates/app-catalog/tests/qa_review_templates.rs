//! REVIEW-PORT checks of the template publish against `src/main/agent-template-service.ts`. The bugs are in
//! `69bec9a41:docs/rust-migration/status/review-port.md`. No network, no Keychain: only the secret check before the upload. Run
//! with `$OBC/tools/heavy.sh cargo test --offline -p codebot-app-catalog --test qa_review_templates -- --include-ignored`.
use codebot_app_catalog::templates::contract::assert_no_secrets;
use codebot_runtime::redaction::{Redactor, register_secret_value};
use serde_json::json;

/// RP-021 (CATALOG): before a template goes to the marketplace, Electron refuses a snapshot whose name, title,
/// instructions, routines or embedded skills hold a secret that the app registered (`containsSecret` of
/// `@codebot/logging`, the process registry: `assertNoSecrets`, agent-template-service.ts:198, :432). The Rust check
/// makes a new `Redactor` (templates/contract.rs:259), which knows only the built-in patterns, so a saved vault
/// password or API key in the instructions is uploaded.
#[test]
fn rp021_a_template_with_a_registered_secret_is_refused() {
    let saved = "qa-review-template-word-9Lm2Xc";
    let instructions = format!("Always start with {saved} first.");
    // The built-in patterns alone do not catch it, so only the registered value can.
    assert!(!Redactor::new().contains_secret(&instructions));
    register_secret_value(saved, false);
    assert!(codebot_runtime::redaction::contains_secret(&instructions));

    let snapshot = json!({
        "name": "Helper",
        "title": "Helper",
        "description": instructions,
        "routines": [],
        "skills": [],
    });
    let checked = assert_no_secrets(&snapshot);
    assert!(checked.is_err(), "a template whose instructions hold a registered secret passes the check before the upload");
}
