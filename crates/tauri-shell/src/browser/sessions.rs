use std::future::Future;
use std::sync::Arc;

use async_trait::async_trait;
use codebot_browser::app::BrowserApp;
use codebot_browser::app::sessions::TabSessionOptions;
use codebot_browser::app::text::{AppError, AppResult};
use codebot_browser::profiles;
use codebot_core::channels::Context;
use codebot_core::member_rules::{AppMemberRules, member_rules};
use codebot_core::prefs::Prefs;
use codebot_core::prefs::agents::wait;
use codebot_core::prefs::browser_profiles::{BrowserSessions, TabSession};
use codebot_core::prefs::fail::{Failure, Outcome};
use codebot_host_admin::fail::Failure as AdminFailure;
use codebot_host_admin::ports::BrowserControl;
use serde_json::{Value, json};

use super::service::Service;

pub(super) struct ProfileOptions {
    prefs: Arc<Prefs>,
    rules: Arc<AppMemberRules>,
}

impl ProfileOptions {
    pub(super) fn new(context: &Context) -> Self {
        Self { prefs: Prefs::shared(context), rules: member_rules(context) }
    }
}

impl TabSessionOptions for ProfileOptions {
    fn browser_profile(&self, agent_id: &str) -> Result<Value, String> {
        self.rules.browser_profile(agent_id).map_err(|error| error.message)
    }

    fn profile_exists(&self, profile_id: &str) -> Result<bool, String> {
        self.prefs.browser_profile_exists(profile_id).map_err(|error| error.message)
    }

    fn profile_proxy(&self, profile_id: &str) -> Result<Option<Value>, String> {
        self.prefs.browser_profile_proxy(profile_id).map_err(|error| error.message)
    }

    fn proxy_status_changed(&self) {
        self.prefs.browser_proxy_status_changed();
    }
}

pub(super) struct SessionPort(pub(super) Arc<Service>);

pub(super) fn install(context: &Context, browser: &Arc<Service>) {
    Prefs::shared(context).install_browser(Arc::new(SessionPort(Arc::clone(browser))));
    codebot_core::channels::host_admin::host_admin(context).set_browser(Arc::new(SessionPort(Arc::clone(browser))));
}

fn session(session: &TabSession) -> profiles::TabSession {
    match session {
        TabSession::Agent { key } => profiles::TabSession::Agent { key: key.clone() },
        TabSession::Profile { profile_id } => profiles::TabSession::Profile { profile_id: profile_id.clone() },
    }
}

fn failure(error: AppError) -> Failure {
    Failure { message: error.message, reference: error.reference, invalid: false }
}

impl SessionPort {
    fn service(&self) -> Arc<BrowserApp> {
        wait(self.0.app())
    }

    fn run<T, Work, Run>(&self, work: Work) -> impl Future<Output = AppResult<T>> + Send + use<T, Work, Run>
    where
        T: Send + 'static,
        Work: FnOnce(Arc<BrowserApp>) -> Run + Send + 'static,
        Run: Future<Output = AppResult<T>> + Send + 'static,
    {
        let browser = Arc::clone(&self.0);
        async move {
            let task = tauri::async_runtime::spawn(async move { work(browser.app().await).await });
            task.await.unwrap_or_else(|error| Err(AppError::new(error.to_string())))
        }
    }
}

impl BrowserSessions for SessionPort {
    fn tab_ids_in_session(&self, tab_session: &TabSession) -> Vec<String> {
        self.service().tab_ids_in_session(&session(tab_session))
    }

    fn list_tab_sessions(&self) -> Vec<(String, TabSession)> {
        let sessions = self.service().list_tab_sessions();
        sessions
            .into_iter()
            .map(|(tab_id, session)| match session {
                profiles::TabSession::Agent { key } => (tab_id, TabSession::Agent { key }),
                profiles::TabSession::Profile { profile_id } => (tab_id, TabSession::Profile { profile_id }),
            })
            .collect()
    }

    fn close(&self, tab_id: &str) -> Outcome<()> {
        let tab_id = tab_id.to_owned();
        wait(self.run(move |service| async move { service.close(&tab_id).await })).map_err(failure)
    }

    fn clear_tab_session(&self, tab_session: &TabSession) -> Outcome<()> {
        let session = session(tab_session);
        wait(self.run(move |service| async move { service.clear_tab_session(&session).await })).map_err(failure)
    }

    fn proxy_failure(&self, proxy_id: &str) -> Value {
        json!(self.service().proxy_failure(proxy_id))
    }

    fn forget_proxy_failure(&self, proxy_id: &str) {
        self.service().forget_proxy_failure(proxy_id);
    }

    fn release_profile_proxy(&self, profile_id: &str) -> Outcome<()> {
        let profile_id = profile_id.to_owned();
        wait(self.run(move |service| async move { service.release_profile_proxy(&profile_id).await })).map_err(failure)
    }
}

#[async_trait]
impl BrowserControl for SessionPort {
    async fn close_all(&self) -> Result<(), AdminFailure> {
        self.run(|service| async move { service.close_all().await }).await.map_err(|error| AdminFailure::text(error.message))
    }

    async fn apply_agent_tab_limit(&self) -> Result<(), AdminFailure> {
        self.run(|service| async move {
            service.apply_agent_tab_limit().await;
            Ok(())
        })
        .await
        .map_err(|error| AdminFailure::text(error.message))
    }
}
