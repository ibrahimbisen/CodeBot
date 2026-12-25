//! `collectProviderUsage` of the agent service (`src/backend/agent/usage-collection.ts` on `AgentUsage` of
//! `src/backend/database/agent-usage.ts`): a usage notification of a provider becomes the usage rows of the agent.
//! The runtime's [`collect`] gives the `startTurn`, `reroute` and `record` calls; this module reads what they need
//! from the database (`turnModel`, `collectionStartedAt`) and applies them, in the order TypeScript does.
//!
//! The `usage.collect` port of the turn engine is [`register_ports`]. A failure answers with an error, and the engine
//! sends `usage_collection_failed`.
//!
//! Owner: RT-WIRE3.
use crate::host::AgentHost;
use crate::providers::drivers::is_key_only_provider;
use codebot_contracts::ui_blocks::js::number_text;
use codebot_db::schema::DbError;
use codebot_db::store::CodeBotDb;
use codebot_db::usage::{AgentUsage, UsageSampleInput, UsageTokens};
use codebot_runtime::usage_collection::{Collect, collect};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// The error that TypeScript gives the turn when a usage row cannot be kept.
const NOT_SAVED: &str = "Usage data could not be saved.";
const USAGE_METHODS: [&str; 2] = ["thread/tokenUsage/updated", "codebot/usage"];
/// The providers with a usage branch of their own (the others share the `pi` branch).
const OWN_BRANCH: [&str; 6] = ["codex", "claude", "antigravity", "opencode", "grok", "acp"];

/// `reportedCostBasis(provider)`.
pub fn reported_cost_basis(provider: &str) -> &'static str {
    match provider {
        "opencode" => "OpenCode session cost report; API-equivalent rates, not subscription charges",
        "grok" => "Grok CLI prompt cost report",
        "pi" => "Pi session cost report; rates of Pi's model list, not subscription charges",
        _ if is_key_only_provider(provider) => {
            "Pi session cost report; rates of Pi's model list, not subscription charges"
        }
        "acp" => "Custom agent session cost report",
        _ => "Claude SDK list-price estimate; https://platform.claude.com/docs/en/about-claude/pricing; verified 2026-09-07",
    }
}

/// `accountUsageCoversModel("opencode", model)`.
fn opencode_account_covers(model: &str) -> bool {
    model.to_lowercase().starts_with("opencode-go/")
}

fn json_text(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_default()
}

fn count_text(count: Option<i64>) -> String {
    count.map_or_else(|| "null".to_string(), |count| count.to_string())
}

/// `sha256(JSON.stringify([counterId, turnId, tokens, reportedCost]))` of `AgentUsage.record` (`usageRecordParams`).
pub fn sample_digest(counter_id: &str, turn_id: &str, tokens: &UsageTokens, reported_cost: Option<f64>) -> String {
    let text = format!(
        "[{},{},{{\"uncachedInput\":{},\"cachedInput\":{},\"cacheCreation\":{},\"output\":{}}},{}]",
        json_text(counter_id),
        json_text(turn_id),
        count_text(tokens.uncached_input),
        count_text(tokens.cached_input),
        count_text(tokens.cache_creation),
        count_text(tokens.output),
        reported_cost.filter(|cost| cost.is_finite()).map_or_else(|| "null".to_string(), number_text),
    );
    Sha256::digest(text.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn number_of(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

fn tokens_of(value: Option<&Value>) -> Result<Option<UsageTokens>, DbError> {
    match value.filter(|value| !value.is_null()) {
        None => Ok(None),
        Some(value) => serde_json::from_value(value.clone())
            .map(Some)
            .map_err(|_| DbError::Message("Invalid usage tokens.".into())),
    }
}

/// The `record` action of [`collect`] as the sample of `db:usage.record`.
fn sample_of(record: &Value) -> Result<UsageSampleInput, DbError> {
    let text = |key: &str| text_of(record, key).unwrap_or_default().to_string();
    let tokens = tokens_of(record.get("tokens"))?.ok_or_else(|| DbError::Message("Invalid usage tokens.".into()))?;
    let reported_cost = number_of(record, "reportedCost");
    let provider = text("provider");
    Ok(UsageSampleInput {
        digest: sample_digest(&text("counterId"), &text("turnId"), &tokens, reported_cost),
        reported_basis: reported_cost_basis(&provider).to_string(),
        agent_id: text("agentId"),
        session_id: text("sessionId"),
        turn_id: text("turnId"),
        model: text("model"),
        counter_id: text("counterId"),
        provider,
        tokens,
        baseline: record.get("baseline").and_then(Value::as_bool).unwrap_or(false),
        reported_cost,
        occurred_at: None,
        last_request_input_tokens: number_of(record, "lastRequestInputTokens"),
        smallest_request_input_tokens: number_of(record, "smallestRequestInputTokens"),
        previous_tokens: tokens_of(record.get("previousTokens"))?,
        cost_counter_id: text_of(record, "costCounterId").map(str::to_string),
        zero_cost_unpriced: record.get("zeroCostUnpriced").and_then(Value::as_bool) == Some(true),
    })
}

/// `collectProviderUsage(usage, agent, session, method, params)` on the database.
pub fn collect_provider_usage(
    db: &CodeBotDb,
    agent: &Value,
    session: &Value,
    method: &str,
    params: &Value,
) -> Result<(), DbError> {
    let usage = AgentUsage::new(db);
    let agent_id = text_of(agent, "id").unwrap_or_default();
    let agent_model = text_of(agent, "model").unwrap_or_default();
    let session_id = text_of(session, "id").unwrap_or_default();
    let provider = text_of(session, "provider").unwrap_or_default();
    let records_usage = USAGE_METHODS.contains(&method);
    let turn_id = text_of(params, "turnId").unwrap_or("baseline");
    // The lookups run only where TypeScript makes them: `turnModel` for every provider but Claude once its usage
    // record is there, `collectionStartedAt` in the shared branch.
    let usage_record = if provider == "codex" {
        params.get("tokenUsage").and_then(|usage| usage.get("total")).is_some_and(Value::is_object)
    } else {
        params.get("usage").is_some_and(Value::is_object)
    };
    let turn_model = if records_usage && provider != "claude" && usage_record {
        usage.turn_model(agent_id, session_id, turn_id)?
    } else {
        None
    };
    let collection_started_at = if records_usage && !OWN_BRANCH.contains(&provider) && usage_record {
        usage.collection_started_at()?
    } else {
        String::new()
    };
    let model = turn_model.as_deref().unwrap_or(agent_model);
    let actions = collect(&Collect {
        agent_id,
        agent_model,
        session_id,
        provider,
        session_created_at: text_of(session, "createdAt").unwrap_or_default(),
        method,
        params,
        turn_model: turn_model.as_deref(),
        collection_started_at: &collection_started_at,
        account_covers_model: provider == "opencode" && opencode_account_covers(model),
        key_only_provider: is_key_only_provider(provider),
    });
    for action in &actions {
        let field = |key: &str| text_of(action, key).unwrap_or_default();
        match field("op") {
            "startTurn" => usage.start_turn(
                field("agentId"),
                field("sessionId"),
                field("turnId"),
                field("provider"),
                field("model"),
            )?,
            "reroute" => usage.reroute(field("agentId"), field("sessionId"), field("turnId"), field("model"))?,
            "record" => usage.record(&sample_of(action.get("record").unwrap_or(&Value::Null))?)?,
            other => tracing::warn!(op = other, "An unknown usage action was skipped."),
        }
    }
    Ok(())
}

/// `sideSessionUsageObserver(kind, usage, agentId, provider, model)`: the usage of a side session (`web-search`, ...)
/// of an agent is kept as the agent's usage, in a session of its own (`{kind}:{uuid}`). A failure is logged.
pub fn side_session_usage_observer(
    host: &Arc<AgentHost>,
    kind: &'static str,
    agent_id: &str,
    provider: &str,
    model: &str,
) -> impl Fn(&str, &Value) + Send + Sync + 'static + use<> {
    let host = Arc::downgrade(host);
    let agent = serde_json::json!({ "id": agent_id, "model": model });
    let session = serde_json::json!({
        "id": format!("{kind}:{}", uuid::Uuid::new_v4()),
        "provider": provider,
        "createdAt": codebot_db::schema::now_iso(),
    });
    move |method: &str, params: &Value| {
        let Some(host) = host.upgrade() else { return };
        let collected = host.with_db(|db| collect_provider_usage(db, &agent, &session, method, params));
        let error = match collected {
            Ok(Ok(())) => return,
            Ok(Err(error)) => error.to_string(),
            Err(error) => error.message,
        };
        tracing::warn!(kind, provider = %session["provider"], %error, "Could not save the usage of a side session.");
    }
}

const STOPPED: &str = "The agent service has stopped.";

/// The `usage.collect` port of the turn engine: `[agent {id, model}, session, method, params]`.
pub fn register_ports(host: &Arc<AgentHost>, scope: &'static str) {
    let weak = Arc::downgrade(host);
    host.ports().answer(scope, "usage.collect", move |request| {
        let host = weak.upgrade().ok_or(STOPPED)?;
        let (agent, session, params) = (request.arg(0).clone(), request.arg(1).clone(), request.arg(3).clone());
        let method = request.arg(2).as_str().unwrap_or_default().to_string();
        let collected = host
            .with_db(|db| collect_provider_usage(db, &agent, &session, &method, &params))
            .map_err(|error| error.message)?;
        if let Err(error) = collected {
            tracing::debug!(%error, method, "Provider usage could not be saved.");
            return Err(NOT_SAVED.into());
        }
        Ok(Value::Null)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_digest_hashes_the_js_json_of_the_sample() {
        let tokens = UsageTokens { uncached_input: Some(10), cached_input: None, cache_creation: Some(0), output: Some(3) };
        let text = r#"["s:grok","t1",{"uncachedInput":10,"cachedInput":null,"cacheCreation":0,"output":3},0.000001]"#;
        let expected: String = Sha256::digest(text.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(sample_digest("s:grok", "t1", &tokens, Some(0.000001)), expected);
        let text = r#"["c","baseline",{"uncachedInput":10,"cachedInput":null,"cacheCreation":0,"output":3},null]"#;
        let expected: String = Sha256::digest(text.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(sample_digest("c", "baseline", &tokens, None), expected);
    }

    #[test]
    fn the_cost_basis_follows_the_provider() {
        assert_eq!(reported_cost_basis("grok"), "Grok CLI prompt cost report");
        assert_eq!(reported_cost_basis("deepseek"), reported_cost_basis("pi"));
        assert!(reported_cost_basis("claude").starts_with("Claude SDK list-price estimate"));
        assert!(opencode_account_covers("OpenCode-Go/kimi"));
        assert!(!opencode_account_covers("anthropic/claude"));
    }
}
