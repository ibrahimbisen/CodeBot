//! The agents' browser tools (`codebot_browser` namespace of the agent host) on the browser service of this app:
//! [`AgentBrowser`] of the app services, installed at the start of the browser. Each call runs as its own task on the
//! app's runtime, as the renderer's browser calls do (see [`super::call`]).
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use codebot_app_services::{AgentBrowser, AgentBrowserCall, AgentCards, AgentSecretPrepared, ServiceError};
use codebot_browser::app::BoxFuture;
use codebot_browser::app::agent::AgentToolCall;
use codebot_browser::app::forms::{CardSecret, CardVault};
use serde_json::Value;

use super::service::Service;

const SECRET_LIMIT: Duration = Duration::from_secs(60);

pub(super) struct AgentPort(pub(super) Arc<Service>);

struct Cards(Arc<dyn AgentCards>);

impl CardVault for Cards {
    fn card(&self, id: &str) -> Option<CardSecret> {
        self.0.card(id).map(|card| CardSecret {
            number: card.number,
            security_code: card.security_code,
            exp_month: card.exp_month,
            exp_year: card.exp_year,
            name_on_card: card.name_on_card,
        })
    }

    fn approved(&self, id: &str, page: &str, frames: &[String]) -> bool {
        self.0.approved(id, page, frames)
    }

    fn approve(&self, id: &str, page: &str, frames: &[String]) -> BoxFuture<Result<bool, String>> {
        let (cards, id, page, frames) = (Arc::clone(&self.0), id.to_string(), page.to_string(), frames.to_vec());
        Box::pin(async move { cards.approve(&id, &page, &frames).await.map_err(|error| error.message) })
    }
}

struct RunningCall<T>(tauri::async_runtime::JoinHandle<T>);

impl<T> Drop for RunningCall<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn run_call<T: Send + 'static>(work: impl Future<Output = T> + Send + 'static) -> Result<T, ServiceError> {
    let mut running = RunningCall(tauri::async_runtime::spawn(work));
    (&mut running.0).await.map_err(|error| ServiceError::new(error.to_string()))
}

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
            cards: call.cards.map(|cards| Arc::new(Cards(cards)) as Arc<dyn CardVault>),
            site_memories: call.site_memories,
        };
        run_call(async move { browser.app().await.handle_agent_tool(call).await }).await
    }

    fn list_tabs(&self) -> Vec<Value> {
        self.0.started().map(|service| service.agent_list_tabs()).unwrap_or_default()
    }

    fn tool_can_use_tab(&self, thread_id: &str, owner_agent_id: Option<&str>, tab_id: &str) -> bool {
        self.0.started().is_some_and(|service| service.agent_can_use_tab(thread_id, owner_agent_id, tab_id))
    }

    fn tagged_tab(&self, tab_id: &str, agent_id: &str, thread_id: Option<&str>) -> Option<(String, String)> {
        self.0.started()?.tagged_tab(tab_id, agent_id, thread_id)
    }

    fn unshare_thread(&self, thread_id: &str) {
        if let Some(service) = self.0.started() {
            service.unshare_agent_thread(thread_id);
        }
    }

    fn begin_takeover(&self, tab_id: &str) -> Result<(), String> {
        match self.0.started() {
            Some(service) => service.begin_agent_takeover(tab_id).map_err(|error| error.message),
            None => Err("The browser tab is not available.".to_string()),
        }
    }

    fn end_takeover(&self, tab_id: &str, completed: bool) {
        if let Some(service) = self.0.started() {
            service.end_agent_takeover(tab_id, completed);
        }
    }

    fn takeover_sign_in_arrived(&self, tab_id: &str) -> Option<bool> {
        self.0.started().map(|service| service.agent_takeover_sign_in_arrived(tab_id))
    }

    fn user_control_tab_for(&self, tool: &str, args: &Value, thread_id: &str, owner_agent_id: Option<&str>) -> Option<String> {
        self.0.started()?.agent_user_control_tab(tool, args, thread_id, owner_agent_id)
    }

    async fn await_user_control_release(&self, tab_id: &str) {
        if let Some(service) = self.0.started() {
            service.await_agent_control_release(tab_id).await;
        }
    }

    fn prepare_secret(&self, thread_id: &str, owner_agent_id: Option<&str>, args: &Value) -> Result<AgentSecretPrepared, Option<String>> {
        let browser = Arc::clone(&self.0);
        let (thread, owner, args) = (thread_id.to_string(), owner_agent_id.map(str::to_string), args.clone());
        blocking(async move {
            let service = browser.app().await;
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
        if let Some(service) = self.0.started() {
            service.cancel_agent_secret(handle);
        }
    }

    fn submit_secret(&self, handle: &str, secret: &str, vault: bool, code: Option<&str>) -> Result<String, String> {
        let browser = Arc::clone(&self.0);
        let (handle, secret, code) = (handle.to_string(), secret.to_string(), code.map(str::to_string));
        blocking(async move {
            let service = browser.app().await;
            service.submit_agent_secret(&handle, &secret, vault, code.as_deref()).await.map(str::to_string)
        })
        .map_err(|_| String::new())?
    }

    fn end_control(&self, thread_id: &str, turn_id: &str) {
        if let Some(service) = self.0.started() {
            service.end_agent_control(thread_id, turn_id);
        }
    }

    async fn close_tab(&self, tab_id: &str) -> Result<(), ServiceError> {
        let Some(service) = self.0.started().cloned() else { return Ok(()) };
        let tab_id = tab_id.to_string();
        let task = tauri::async_runtime::spawn(async move { service.close(&tab_id).await });
        match task.await {
            Ok(result) => result.map_err(|error| ServiceError::new(error.message)),
            Err(error) => Err(ServiceError::new(error.to_string())),
        }
    }

    async fn clear_agent_session(&self, agent_id: &str) -> Result<(), ServiceError> {
        let (browser, agent_id) = (Arc::clone(&self.0), agent_id.to_string());
        let cleared = run_call(async move { browser.app().await.clear_agent_session(&agent_id).await }).await?;
        cleared.map_err(|error| ServiceError::new(error.message))
    }
}

/// Runs the future on the app's runtime and waits for it on this thread (the attention ports are not async). The work
/// and the wait end after 60 s.
fn blocking<T: Send + 'static>(work: impl std::future::Future<Output = T> + Send + 'static) -> Result<T, Option<String>> {
    blocking_for(SECRET_LIMIT, work)
}

fn blocking_for<T: Send + 'static>(limit: Duration, work: impl std::future::Future<Output = T> + Send + 'static) -> Result<T, Option<String>> {
    let (sender, receiver) = std::sync::mpsc::channel();
    tauri::async_runtime::spawn(async move {
        let _ = sender.send(tokio::time::timeout(limit, work).await);
    });
    receiver.recv().ok().and_then(Result::ok).ok_or_else(|| Some("The browser did not answer.".to_string()))
}

#[cfg(test)]
mod tests {
    use std::future::pending;

    use super::*;

    struct Ended(Option<tokio::sync::oneshot::Sender<()>>);

    impl Drop for Ended {
        fn drop(&mut self) {
            let _ = self.0.take().map(|ended| ended.send(()));
        }
    }

    #[tokio::test]
    async fn a_stopped_call_ends_its_work_in_the_browser() {
        assert_eq!(run_call(async { 7 }).await.map_err(|error| error.message), Ok(7));
        let (sender, ended) = tokio::sync::oneshot::channel();
        let (started, start) = tokio::sync::oneshot::channel();
        let guard = Ended(Some(sender));
        let call = tokio::spawn(run_call(async move {
            let _guard = guard;
            let _ = started.send(());
            pending::<()>().await;
        }));
        start.await.unwrap();
        call.abort();
        tokio::time::timeout(Duration::from_secs(10), ended).await.expect("the work goes on after the stop").unwrap();
    }

    #[tokio::test]
    async fn work_that_reaches_its_limit_ends() {
        let (sender, ended) = tokio::sync::oneshot::channel();
        let guard = Ended(Some(sender));
        let waited = tokio::task::spawn_blocking(move || {
            blocking_for(Duration::from_millis(50), async move {
                let _guard = guard;
                pending::<()>().await;
            })
        });
        assert_eq!(waited.await.unwrap(), Err(Some("The browser did not answer.".to_string())));
        tokio::time::timeout(Duration::from_secs(10), ended).await.expect("the work goes on after the limit").unwrap();
        let answered = tokio::task::spawn_blocking(|| blocking_for(Duration::from_secs(10), async { 7 }));
        assert_eq!(answered.await.unwrap(), Ok(7));
    }
}
