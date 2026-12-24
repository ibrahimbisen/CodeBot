//! The channels that this computer runs for one member of its server: the leftover limits as the member sees them, and the
//! customer list with the name of the member at each change.
use std::sync::Arc;

use codebot_app_catalog::error::ChannelError;
use codebot_app_catalog::{crm, leftover};
use codebot_host::api_routes::{ServiceFailure, js_slice};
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

/// The person of a change, as the activity of a customer shows it.
fn person(member: &MemberSummary) -> crm::store::Actor {
    let name = member.name.as_deref().map(str::trim).filter(|name| !name.is_empty());
    let name = name.or(member.email.as_deref()).unwrap_or(&member.username);
    crm::store::Actor { kind: "person", id: Some(member.id.clone()), name: Some(js_slice(name, NAME_LIMIT)) }
}
