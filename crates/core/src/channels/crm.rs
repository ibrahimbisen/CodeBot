//! `crm` (`IPC_ENDPOINTS.crm`), owner CATALOG. Electron: `src/main/ipc/crm-handlers.ts`. The CRM and its handlers are
//! in `codebot_app_catalog::crm`.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group, SECRET_STORAGE_UNAVAILABLE};
use codebot_app_catalog::crm::store::{random_ids, system_clock};
use codebot_app_catalog::crm::{Crm, CrmOptions};
use codebot_bridge::server::Registry;
use std::sync::Arc;

pub const GROUP: Group = Group {
    name: "crm",
    requests: &[
        "crm:overview",
        "crm:customers",
        "crm:payments",
        "crm:activity",
        "crm:apply",
        "crm:source-connect",
        "crm:source-disconnect",
        "crm:source-sync",
        "crm:settings",
        "crm:set-settings",
    ],
    // Every CRM channel routes a call for another server itself (`remote(serverId, CRM_ROUTES.x, ...)`).
    remote: &[
        "crm:overview",
        "crm:customers",
        "crm:payments",
        "crm:activity",
        "crm:apply",
        "crm:source-connect",
        "crm:source-disconnect",
        "crm:source-sync",
        "crm:settings",
        "crm:set-settings",
    ],
    // `crm-changed` goes out as an event of the agent service (`notifyCrmChanged`: `agent:event`).
    events: &[],
    register,
};

/// `TEARDOWN_ORDER.crm` of application-services.ts.
const TEARDOWN_ORDER: f64 = 103.75;

fn register(registry: &mut Registry, context: &Context) {
    let services = context.services.clone();
    let crm = Crm::new(CrmOptions {
        user_data: context.user_data.clone(),
        db: Arc::clone(&context.db),
        cipher: Arc::new(context.cipher(SECRET_STORAGE_UNAVAILABLE)),
        // `app.isPackaged`: a release build.
        stripe_api_base: codebot_app_catalog::dev_stripe_api_base(context.packaged),
        clock: system_clock(),
        ids: random_ids(),
        changed: Arc::new(move || services.agents().notify_crm_changed()),
    });
    *context.shared(|_| KeptCrm::default()).0.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&crm));
    codebot_app_catalog::crm::register(registry, &crm, &context.services);
    context.on_shutdown(TEARDOWN_ORDER, "the CRM", move || async move { crm.stop() });
}

/// The app's CRM, kept for the agents' CRM tools and the people on other computers.
#[derive(Default)]
struct KeptCrm(std::sync::RwLock<Option<Arc<Crm>>>);

pub fn app_crm(context: &Context) -> Option<Arc<Crm>> {
    context.shared(|_| KeptCrm::default()).0.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// Gives the agents' CRM tools (`codebot.crm_find`, `crm_customer`, `crm_payments`, `crm_propose`) the app's CRM.
pub fn connect_agent_tools(host: &codebot_agent_host::AgentHost, context: &Context) {
    codebot_agent_host::tools::crm::set_crm_tools(host, Some(Arc::new(AgentCrmTools(context.clone()))));
}

struct AgentCrmTools(Context);

type CrmAnswer<T> = codebot_agent_host::providers::BoxFuture<Result<T, codebot_agent_host::tools::crm::CrmFailure>>;

impl AgentCrmTools {
    /// Runs `work` on the CRM on a blocking thread; a `CrmError` is a refusal for the model.
    fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Crm) -> codebot_app_catalog::crm::store::CrmResult<T> + Send + 'static,
    ) -> CrmAnswer<T> {
        use codebot_agent_host::tools::crm::CrmFailure;
        use codebot_app_catalog::sql::Fail;
        let crm = app_crm(&self.0);
        Box::pin(async move {
            let Some(crm) = crm else { return Err(CrmFailure::Failed("The CRM is unavailable.".to_owned())) };
            match tokio::task::spawn_blocking(move || work(&crm)).await {
                Ok(Ok(value)) => Ok(value),
                Ok(Err(Fail::Expected(error))) => Err(CrmFailure::Refused(error.message)),
                Ok(Err(Fail::Defect(error))) => Err(CrmFailure::Failed(error.message)),
                Err(_) => Err(CrmFailure::Failed("The CRM call stopped.".to_owned())),
            }
        })
    }
}

impl codebot_agent_host::tools::crm::CrmTools for AgentCrmTools {
    fn find(&self, agent_id: &str, input: serde_json::Value) -> CrmAnswer<serde_json::Value> {
        let agent_id = agent_id.to_owned();
        self.run(move |crm| crm.agent_find(&agent_id, &input))
    }

    fn customer(&self, agent_id: &str, customer_id: &str) -> CrmAnswer<serde_json::Value> {
        let (agent_id, customer_id) = (agent_id.to_owned(), customer_id.to_owned());
        self.run(move |crm| crm.agent_customer(&agent_id, &customer_id))
    }

    fn payments(&self, agent_id: &str, input: serde_json::Value) -> CrmAnswer<serde_json::Value> {
        let agent_id = agent_id.to_owned();
        self.run(move |crm| crm.agent_payments(&agent_id, &input))
    }

    fn propose(&self, agent_id: &str, change: serde_json::Value, reason: String, thread_id: Option<String>) -> CrmAnswer<String> {
        let agent_id = agent_id.to_owned();
        self.run(move |crm| crm.agent_propose(&agent_id, &change, &reason, thread_id.as_deref()))
    }
}
