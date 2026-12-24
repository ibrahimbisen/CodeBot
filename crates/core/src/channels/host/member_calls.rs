//! The channels that this computer runs for one member of its server: the leftover limits as the member sees them, the
//! customer list with the name of the member at each change, and the agents that the member brings from another app.
use std::sync::Arc;

use codebot_app_catalog::error::ChannelError;
use codebot_app_catalog::import::service::Caller;
use codebot_app_catalog::import::{AgentImport, contract};
use codebot_app_catalog::{crm, leftover};
use codebot_host::api_routes::agent_import::TeamAgentImport;
use codebot_host::api_routes::{ServiceFailure, js_slice};
use codebot_host::ports::BoxFuture;
use codebot_team::auth::can_administer_server;
use codebot_team::store::MemberSummary;
use serde_json::{Value, json};

use crate::channels::Context;

/// `ACTOR_NAME_LIMIT`.
const NAME_LIMIT: usize = 200;

pub fn has(channel: &str) -> bool {
    leftover::METHODS.contains(&channel) || crm::METHODS.contains(&channel)
}

fn refused(error: ChannelError) -> ServiceFailure {
    ServiceFailure::Input(error.message)
}

fn failed(error: ChannelError) -> ServiceFailure {
    ServiceFailure::Failed(error.message)
}

pub async fn call(context: &Context, member: &MemberSummary, channel: &str, payload: Value) -> Result<Value, ServiceFailure> {
    if leftover::METHODS.contains(&channel) {
        let input = leftover::Input::of(channel, Some(&payload)).map_err(refused)?;
        let host = Arc::clone(&crate::channels::leftover::shared(context).0);
        let viewer = host.viewer_of(&json!({ "id": member.id, "role": member.role })).await;
        return leftover::run(&host, &viewer, input).await.map_err(failed);
    }
    let input = crm::input_of(channel, Some(&payload)).map_err(refused)?;
    let Some(app) = crate::channels::crm::app_crm(context) else {
        return Err(ServiceFailure::Failed(format!("The app does not answer {channel} yet.")));
    };
    crm::run(&app, channel, input, person(member)).await.map_err(failed)
}

/// `options.agentImport`: the import of the app for the members.
pub struct MemberImport(pub Arc<AgentImport>);

impl TeamAgentImport for MemberImport {
    fn stage<'a>(&'a self, zip: &'a [u8], owner: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move { self.0.exports().stage_whole(zip.to_vec(), owner).await.map_err(failed) })
    }

    fn open<'a>(&'a self, size: u64, owner: &'a str) -> BoxFuture<'a, Result<String, ServiceFailure>> {
        Box::pin(async move { self.0.exports().open_upload(size, owner).await.map_err(failed) })
    }

    fn write<'a>(
        &'a self,
        upload_id: &'a str,
        offset: u64,
        part: &'a [u8],
        owner: &'a str,
    ) -> BoxFuture<'a, Result<u64, ServiceFailure>> {
        Box::pin(async move { self.0.exports().write_upload(upload_id, offset, part.to_vec(), owner).await.map_err(failed) })
    }

    fn stage_parts<'a>(&'a self, upload_id: &'a str, owner: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move { self.0.exports().stage_parts(upload_id, owner).await.map_err(failed) })
    }

    fn apply<'a>(&'a self, input: Value, member: &'a MemberSummary) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            let (token, keys, channel_keys) = contract::parse_apply(Some(&input)).map_err(refused)?;
            let caller = Caller {
                id: member.id.clone(),
                name: member.name.clone().unwrap_or_else(|| "Team member".to_owned()),
                timezone: input["timezone"].as_str().map(str::to_owned),
                revise_skills: can_administer_server(Some(member.role)),
            };
            self.0.exports().apply_of(&token, &keys, &channel_keys, caller).await.map_err(failed)
        })
    }

    fn discard(&self, token: &str, owner: &str) {
        self.0.exports().discard_of(token, owner);
    }
}

/// The person of a change, as the activity of a customer shows it.
fn person(member: &MemberSummary) -> crm::store::Actor {
    let name = member.name.as_deref().map(str::trim).filter(|name| !name.is_empty());
    let name = name.or(member.email.as_deref()).unwrap_or(&member.username);
    crm::store::Actor { kind: "person", id: Some(member.id.clone()), name: Some(js_slice(name, NAME_LIMIT)) }
}
