//! `agent:generate-profile`, `agent:save-profile`, `agent:ask-side-question`, `agent:save-skill-suggestion`.
//!
//! Owner: RT-WIRE3. Each channel is added to [`METHODS`] when its handler is registered here (the Tauri shell passes
//! only these names to the core). `agent:generate-profile` and `agent:ask-side-question` (AGENT-MODEL) call a model on
//! a profile client: [`service`], over the one-shot generation of [`generation`].
use crate::error::AgentResult;
use crate::host::AgentHost;
use crate::request::scoped_payload;
use codebot_bridge::server::Registry;
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub mod clients;
pub mod flat_background;
pub mod generation;
pub mod git_text;
pub mod service;
pub mod side_question;
pub mod workflow;
pub mod workflow_error;

pub const GENERATE_PROFILE: &str = "agent:generate-profile";
pub const ASK_SIDE_QUESTION: &str = "agent:ask-side-question";
pub const DRAFT_GIT_TEXT: &str = "agent:draft-git-text";

pub const METHODS: &[&str] = &[GENERATE_PROFILE, ASK_SIDE_QUESTION, DRAFT_GIT_TEXT];

type Work<T> = fn(Arc<AgentHost>, T) -> Pin<Box<dyn Future<Output = AgentResult<Value>>>>;

/// Registers one channel (`scopedHandler`, the local branch): the renderer connection is kept, the payload decoded
/// and the work runs on the agent thread.
fn channel<T: Send + 'static>(
    registry: &mut Registry,
    host: &Arc<AgentHost>,
    method: &'static str,
    decode: fn(&Value) -> AgentResult<T>,
    work: Work<T>,
) {
    let host = Arc::clone(host);
    registry.register(method, move |call| {
        let host = Arc::clone(&host);
        async move {
            host.remember(&call);
            let input = decode(&scoped_payload(&call.params)?)?;
            Ok(host.run(move |host| work(host, input)).await??)
        }
    });
}

pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    channel(registry, host, GENERATE_PROFILE, service::parse_generate, |host, input| {
        Box::pin(async move { service::generate_profile(&host, &input).await })
    });
    channel(registry, host, ASK_SIDE_QUESTION, service::parse_question, |host, input| {
        Box::pin(async move { service::ask_side_question(&host, &input).await })
    });
    channel(registry, host, DRAFT_GIT_TEXT, git_text::parse, |host, input| {
        Box::pin(async move { git_text::draft(&host, &input).await })
    });
}
