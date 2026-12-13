//! `hostBorrow` (`IPC_ENDPOINTS.hostBorrow`), owner SRV1-B. Electron: `src/main/ipc/host-borrow-handlers.ts`; the
//! service is `codebot_servers::host_borrow` (`host-borrow-service.ts`).
//!
//! How to add a channel: `docs/rust-migration/status/tauri-ipc.md`, "How to add a channel".
use super::servers::app_servers;
use super::{Context, Group};
use codebot_bridge::server::Registry;
use codebot_agent_host::providers::person_accounts::{PersonAccountsSource, PersonPoolRule, set_person_accounts_source};
use codebot_servers::host_borrow::{HOST_BORROW_PREFERENCE_FILE, HostBorrowConfig, HostBorrowService, handlers};
use codebot_team::auth::{TeamRole, can_administer_server};
use serde_json::Value;
use std::sync::{Arc, OnceLock};

pub const GROUP: Group = Group {
    name: "hostBorrow",
    requests: &[
        "host-borrow:get-status",
        "host-borrow:set-pool",
        "host-borrow:remove-account",
        "host-borrow:get-overview",
        "host-borrow:set-settings",
        "host-borrow:stop-all",
    ],
    remote: &[
        "host-borrow:get-status",
        "host-borrow:set-pool",
        "host-borrow:remove-account",
        "host-borrow:get-overview",
        "host-borrow:set-settings",
        "host-borrow:stop-all",
    ],
    events: &[],
    register,
};

/// `TEARDOWN_ORDER.providerAccountsHost` ("The sharing rule of this computer").
const TEARDOWN_ORDER: f64 = 27.0;

/// The one sharing rule of the app ([`Context::shared`]).
struct SharingRule(Arc<HostBorrowService>);

/// The sharing rule of this computer (`hostBorrow` of `application-services.ts`): made, loaded and checked every 30
/// seconds at the first use, closed at the app's stop. The Team API routes and the agent service use this one.
pub fn service(context: &Context) -> Arc<HostBorrowService> {
    Arc::clone(&context.shared(|context| SharingRule(make(context))).0)
}

/// `powerMonitor.getSystemIdleTime()`: whole seconds; 0 when the system does not tell (as Electron).
fn idle_seconds() -> Option<f64> {
    Some(codebot_os::idle::idle_seconds().map_or(0.0, |seconds| seconds as f64))
}

fn make(context: &Context) -> Arc<HostBorrowService> {
    let borrow = HostBorrowService::new(HostBorrowConfig {
        path: context.user_data.join(HOST_BORROW_PREFERENCE_FILE),
        services: context.services.clone(),
        idle_seconds: Arc::new(idle_seconds),
        now: None,
    });
    // Electron does not start when the file cannot be read (`await runCauseEffect(hostBorrow.load())`); here the
    // other channels go on, and this rule keeps its defaults.
    match borrow.load() {
        Ok(()) => set_person_accounts_source(Some(Arc::new(BorrowPeople {
            borrow: Arc::clone(&borrow),
            context: context.clone(),
            parts: OnceLock::new(),
        }))),
        Err(error) => tracing::error!(error = %error, "the sharing rule of this computer could not be read"),
    }
    let closing = Arc::clone(&borrow);
    context.on_shutdown(TEARDOWN_ORDER, "The sharing rule of this computer", move || async move {
        set_person_accounts_source(None);
        closing.close();
    });
    borrow
}

struct PeopleParts {
    access: Arc<codebot_host_admin::access::AgentAccessStore>,
    team: codebot_team::store::SharedTeamStore,
    agents: Arc<codebot_agent_host::host::AgentHost>,
}

struct BorrowPeople {
    borrow: Arc<HostBorrowService>,
    context: Context,
    parts: OnceLock<PeopleParts>,
}

impl BorrowPeople {
    fn parts(&self) -> &PeopleParts {
        self.parts.get_or_init(|| PeopleParts {
            access: Arc::clone(super::host_admin::host_admin(&self.context).access()),
            team: super::host::app_host(&self.context).team_api().store(),
            agents: super::agent::host(&self.context),
        })
    }

    fn member_role(&self, member_id: &str) -> Option<TeamRole> {
        let store = self.parts().team.lock();
        store.member(member_id).map(|member| member.role).or_else(|| {
            if !store.configured() {
                return None;
            }
            store.list_members().ok()?.into_iter().find(|member| member.id == member_id).map(|member| member.role)
        })
    }
}

impl PersonAccountsSource for BorrowPeople {
    fn owner_of(&self, account_id: &str) -> Option<String> {
        self.borrow.owner_of(account_id).filter(|owner| !owner.is_empty())
    }

    fn pending_owner(&self, provider: &str) -> Option<String> {
        self.borrow.pending_owner(provider)
    }

    fn claim_new(&self, provider: &str, account_id: &str, owner: &str) {
        self.borrow.claim_new(provider, account_id, owner);
    }

    fn person_of(&self, agent_id: &str) -> Option<String> {
        let parts = self.parts();
        let server_id = parts.team.lock().identity()?.server_id;
        let codebot_host_admin::access::Levels::Open(state) = parts.access.levels(&server_id) else { return None };
        let member_id = state.owners.as_ref()?.get(agent_id)?.as_str().filter(|id| !id.is_empty())?.to_owned();
        if can_administer_server(self.member_role(&member_id)) {
            return None;
        }
        Some(member_id)
    }

    fn fallback(&self, member_id: &str) -> bool {
        self.borrow.fallback(member_id)
    }

    fn has_own_account(&self, member_id: &str, provider: &str) -> bool {
        self.parts().agents.providers().person_rows().iter().any(|row| {
            row.get("provider").and_then(Value::as_str) == Some(provider)
                && row.get("state").and_then(Value::as_str) == Some("connected")
                && row.get("id").and_then(Value::as_str).and_then(|id| self.owner_of(id)).as_deref() == Some(member_id)
        })
    }

    fn pool_on(&self, member_id: &str, provider: &str) -> bool {
        self.borrow.pool_on(member_id, provider)
    }

    fn rule(&self, person: Option<&str>, provider: &str) -> Option<PersonPoolRule> {
        let rule = self.borrow.rule(person, provider);
        Some(PersonPoolRule {
            min_left_percent: rule.get("minLeftPercent")?.as_f64()?,
            reset_within_hours: rule.get("resetWithinHours")?.as_f64()?,
        })
    }

    fn may_start(&self, agent_id: &str) -> bool {
        self.person_of(agent_id).is_none() || self.borrow.state().borrowable
    }
}

fn register(registry: &mut Registry, context: &Context) {
    let borrow = service(context);
    // Electron answers only after the server list is read (`remoteServers.load()` at the start).
    let servers = app_servers(context);
    for channel in GROUP.requests {
        let services = context.services.clone();
        let borrow = Arc::clone(&borrow);
        let servers = Arc::clone(&servers);
        registry.register(channel, move |call| {
            let services = services.clone();
            let borrow = Arc::clone(&borrow);
            let servers = Arc::clone(&servers);
            async move {
                servers.ready().await;
                handlers::answer(&services, &borrow, &call.method, &call.params).await
            }
        });
    }
}
