//! `customAgentUsage()` of `src/backend/agent/provider-runtime.ts`: the answers of the custom agents to their own usage
//! prompts.
use super::ProviderRuntime;
use codebot_runtime::js_text::utf16_head;
use codebot_runtime::redaction::redact_text;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// `CUSTOM_AGENT_USAGE_REUSE_MS`.
const REUSE: Duration = Duration::from_secs(60);
/// `CUSTOM_AGENT_USAGE_WAKE_MS`: a process that was closed while idle starts for a usage read once in this time.
const WAKE: Duration = Duration::from_secs(60 * 60);
/// `CUSTOM_AGENT_LIMITS.usageAnswer`.
const ANSWER_LIMIT: usize = 4_000;
/// `CUSTOM_AGENT_DEFAULT_MODEL`.
const DEFAULT_MODEL: &str = "default";

struct Reading {
    prompt: String,
    text: Option<String>,
    read_at: Instant,
}

/// `#customAgentUsage`, behind `#customAgentUsageLock` (one read at a time).
#[derive(Default)]
pub(super) struct CustomAgentUsage(tokio::sync::Mutex<HashMap<String, Reading>>);

fn kept(agents: &[(String, String)], readings: &HashMap<String, Reading>) -> Vec<Value> {
    agents
        .iter()
        .filter_map(|(id, _)| readings.get(id)?.text.as_ref().map(|text| json!({ "id": id, "text": text })))
        .collect()
}

impl ProviderRuntime {
    pub async fn custom_agent_usage(&self) -> Vec<Value> {
        let mut readings = self.custom_usage.0.lock().await;
        let agents: Vec<(String, String)> = self
            .context()
            .custom_agent_summaries()
            .unwrap_or_default()
            .iter()
            .filter_map(|agent| Some((agent.get("id")?.as_str()?.to_string(), agent.get("usagePrompt")?.as_str()?.to_string())))
            .collect();
        readings.retain(|id, _| agents.iter().any(|(known, _)| known == id));
        let (off, released, paused, has_client) = {
            let state = self.state();
            (state.off.contains("acp"), state.released.contains("acp"), state.start_paused("acp"), state.has_client("acp"))
        };
        if agents.is_empty() || off {
            return Vec::new();
        }
        let read_within = |limit: Duration| {
            agents.iter().all(|(id, prompt)| {
                readings.get(id).is_some_and(|reading| reading.prompt == *prompt && reading.read_at.elapsed() < limit)
            })
        };
        if read_within(REUSE) || (released && read_within(WAKE)) || paused {
            return kept(&agents, &readings);
        }
        if !has_client && let Err(error) = self.ensure_provider("acp").await {
            tracing::warn!(provider = "acp", message = %self.redact_mcp(&error.message()), "Could not read custom agent usage.");
        }
        let Some(handle) = self.state().client("acp") else { return kept(&agents, &readings) };
        let mut reads = Vec::new();
        for (id, prompt) in &agents {
            let client = Arc::clone(&handle.client);
            let params = json!({ "model": format!("{id}/{DEFAULT_MODEL}"), "prompt": prompt });
            reads.push(self.io.spawn(async move {
                match tokio::time::timeout(READ_TIMEOUT, client.request("codebot/usageText", params, None)).await {
                    Ok(answer) => answer.map_err(|failure| failure.message()),
                    Err(_) => Err("Usage read timed out.".to_string()),
                }
            }));
        }
        for ((id, prompt), read) in agents.iter().zip(reads) {
            let answer = read.await.unwrap_or_else(|error| Err(error.to_string()));
            let text = match answer {
                Ok(answer) => {
                    let text = redact_text(answer.get("text").and_then(Value::as_str).unwrap_or_default());
                    Some(utf16_head(text.trim(), ANSWER_LIMIT)).filter(|text| !text.is_empty())
                }
                Err(message) => {
                    tracing::warn!(provider = "acp", message = %self.redact_mcp(&message), "Could not read custom agent usage.");
                    let previous = readings.get(id).filter(|previous| previous.prompt == *prompt);
                    previous.and_then(|previous| previous.text.clone())
                }
            };
            readings.insert(id.clone(), Reading { prompt: prompt.clone(), text, read_at: Instant::now() });
        }
        kept(&agents, &readings)
    }
}
