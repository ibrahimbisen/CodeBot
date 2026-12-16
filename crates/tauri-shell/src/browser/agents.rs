//! The agents' browser tools (`codebot_browser` namespace of the agent host) on the browser service of this app:
//! [`AgentBrowser`] of the app services, installed at the start of the browser. Each call runs as its own task on the
//! app's runtime, as the renderer's browser calls do (see [`super::call`]).
use std::sync::Arc;

use async_trait::async_trait;
use codebot_app_services::{AgentBrowser, AgentBrowserCall, AgentSecretPrepared, ServiceError};
use codebot_browser::app::agent::AgentToolCall;
use serde_json::Value;

use super::Browser;

pub(super) struct AgentPort(pub(super) Arc<Browser>);

#[async_trait]
impl AgentBrowser for AgentPort {
    async fn handle_dynamic_tool(&self, call: AgentBrowserCall) -> Result<Value, ServiceError> {
        let browser = Arc::clone(&self.0);
        let call = AgentToolCall {
            tool: call.tool,
            args: call.args,
            thread_id: call.thread_id,
            turn_id: call.turn_id,
            owner_agent_id: call.owner_agent_id,
            parse_step: call.parse_step,
        };
        let task = tauri::async_runtime::spawn(async move { browser.service().await.handle_agent_tool(call).await });
        task.await.map_err(|error| ServiceError::new(error.to_string()))
    }

    fn list_tabs(&self) -> Vec<Value> {
        self.0.service.get().map(|service| service.agent_list_tabs()).unwrap_or_default()
    }

    fn tool_can_use_tab(&self, thread_id: &str, owner_agent_id: Option<&str>, tab_id: &str) -> bool {
        self.0.service.get().is_some_and(|service| service.agent_can_use_tab(thread_id, owner_agent_id, tab_id))
    }

    fn begin_takeover(&self, tab_id: &str) -> Result<(), String> {
        match self.0.service.get() {
            Some(service) => service.begin_agent_takeover(tab_id).map_err(|error| error.message),
            None => Err("The browser tab is not available.".to_string()),
        }
    }

    fn end_takeover(&self, tab_id: &str) {
        if let Some(service) = self.0.service.get() {
            service.end_agent_takeover(tab_id);
        }
    }

    fn user_control_tab_for(&self, tool: &str, args: &Value, thread_id: &str, owner_agent_id: Option<&str>) -> Option<String> {
        self.0.service.get()?.agent_user_control_tab(tool, args, thread_id, owner_agent_id)
    }

    async fn await_user_control_release(&self, tab_id: &str) {
        if let Some(service) = self.0.service.get() {
            service.await_agent_control_release(tab_id).await;
        }
    }

    fn prepare_secret(&self, thread_id: &str, owner_agent_id: Option<&str>, args: &Value) -> Result<AgentSecretPrepared, Option<String>> {
        let browser = Arc::clone(&self.0);
        let (thread, owner, args) = (thread_id.to_string(), owner_agent_id.map(str::to_string), args.clone());
        blocking(async move {
            let service = browser.service().await;
            service.prepare_agent_secret(&thread, owner.as_deref(), &args).await.map_err(|error| Some(error.message))
        })
        .map_err(|error| error)?
        .map(|prepared| AgentSecretPrepared {
            handle: prepared.handle,
            method: prepared.method,
            origin: prepared.origin,
            digits: prepared.digits,
            agent_scripted_origin: prepared.agent_scripted_origin,
            vault_fillable: prepared.vault_fillable,
            with_code: prepared.with_code,
        })
    }

    fn cancel_secret(&self, handle: &str) {
        if let Some(service) = self.0.service.get() {
            service.cancel_agent_secret(handle);
        }
    }

    fn submit_secret(&self, handle: &str, secret: &str, vault: bool, code: Option<&str>) -> Result<String, String> {
        let browser = Arc::clone(&self.0);
        let (handle, secret, code) = (handle.to_string(), secret.to_string(), code.map(str::to_string));
        blocking(async move {
            let service = browser.service().await;
            service.submit_agent_secret(&handle, &secret, vault, code.as_deref()).await.map(str::to_string)
        })
        .map_err(|_| String::new())?
    }

    fn end_control(&self, thread_id: &str, turn_id: &str) {
        if let Some(service) = self.0.service.get() {
            service.end_agent_control(thread_id, turn_id);
        }
    }

    async fn close_tab(&self, tab_id: &str) -> Result<(), ServiceError> {
        let Some(service) = self.0.service.get().cloned() else { return Ok(()) };
        let tab_id = tab_id.to_string();
        let task = tauri::async_runtime::spawn(async move { service.close(&tab_id).await });
        match task.await {
            Ok(result) => result.map_err(|error| ServiceError::new(error.message)),
            Err(error) => Err(ServiceError::new(error.to_string())),
        }
    }
}

/// Runs the future on the app's runtime and waits for it on this thread (the attention ports are not async). The wait
/// ends after 60 s.
fn blocking<T: Send + 'static>(work: impl std::future::Future<Output = T> + Send + 'static) -> Result<T, Option<String>> {
    let (sender, receiver) = std::sync::mpsc::channel();
    tauri::async_runtime::spawn(async move {
        let _ = sender.send(work.await);
    });
    receiver.recv_timeout(std::time::Duration::from_secs(60)).map_err(|_| Some("The browser did not answer.".to_string()))
}
