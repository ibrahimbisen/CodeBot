//! The routes that pass a request on to one channel of the app: the leftover limits, the customer list (CRM), the custom
//! agents, the registry of ACP agents, the import of Hermes and the places for the results of routines
//! (`route-leftover-limits.ts`, `route-crm.ts`, `route-custom-agents.ts`, `route-acp-registry.ts`,
//! `route-hermes-import.ts`, `route-routine-results.ts`). The connections are in `connections.rs`.
use std::sync::Arc;

use codebot_team::error::HttpError;
use serde_json::{Value, json};

use super::agent_view::require_admin;
use super::app_calls::TeamAppCalls;
use super::threads::BODY_BUDGET;
use super::{RouteAnswer, RouteRequest, agent_import, connections};
use crate::texts::text;

const LEFTOVER_CAPABILITY: &str = "leftover-limits-v1";
const CRM_CAPABILITY: &str = "crm-v1";
const CUSTOM_AGENTS_CAPABILITY: &str = "custom-agents-v1";
const ACP_REGISTRY_CAPABILITY: &str = "acp-registry-v1";
const HERMES_IMPORT_CAPABILITY: &str = "hermes-import-v1";
pub const ROUTINE_RESULTS_CAPABILITY: &str = "routine-results-v1";
const ROUTINE_RESULTS_WHATSAPP_CAPABILITY: &str = "routine-results-whatsapp-v1";
/// The largest list of connections that the other computer reads.
const CONNECTION_LIMIT: usize = 32;
/// `ROUTINE_RESULTS_PLACE_LIMIT`.
const PLACE_LIMIT: usize = 10_000;

/// Who may ask, and which texts of a refusal the other computer gets.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Rule {
    /// Each member, for the member: the texts of the app.
    Member,
    /// Owners and admins, with the name of the person: the texts of the app.
    NamedAdmin,
    /// Owners and admins: the texts of the app.
    Admin,
    /// Owners and admins: each text without its secrets, as the reason can come from a program of this computer.
    AdminAnyText,
}

pub(super) struct Feature {
    pub capability: &'static str,
    /// The answer when this app or the other one does not have the feature.
    pub unsupported: &'static str,
    pub rule: Rule,
    /// The status of a refusal of the app.
    pub refused: u16,
    pub routes: &'static [(&'static str, &'static str)],
}

const FEATURES: &[Feature] = &[
    Feature {
        capability: LEFTOVER_CAPABILITY,
        unsupported: "error.team.leftoverUnsupported",
        rule: Rule::Member,
        refused: 409,
        routes: &[
            ("/v1/leftover-limits", "leftover:overview"),
            ("/v1/leftover-limits/settings", "leftover:save-settings"),
            ("/v1/leftover-limits/jobs/add", "leftover:add-job"),
            ("/v1/leftover-limits/jobs/remove", "leftover:remove-job"),
            ("/v1/leftover-limits/jobs/start", "leftover:start-job"),
        ],
    },
    Feature {
        capability: CRM_CAPABILITY,
        unsupported: "error.crm.serverTooOld",
        rule: Rule::NamedAdmin,
        refused: 400,
        routes: &[
            ("/v1/crm/overview", "crm:overview"),
            ("/v1/crm/customers", "crm:customers"),
            ("/v1/crm/payments", "crm:payments"),
            ("/v1/crm/activity", "crm:activity"),
            ("/v1/crm/apply", "crm:apply"),
            ("/v1/crm/source-connect", "crm:source-connect"),
            ("/v1/crm/source-disconnect", "crm:source-disconnect"),
            ("/v1/crm/source-sync", "crm:source-sync"),
            ("/v1/crm/settings", "crm:settings"),
            ("/v1/crm/set-settings", "crm:set-settings"),
        ],
    },
    Feature {
        capability: CUSTOM_AGENTS_CAPABILITY,
        unsupported: "error.provider.customAgentsUnavailable",
        rule: Rule::AdminAnyText,
        refused: 409,
        routes: &[
            ("/v1/admin/custom-agents/list", "custom-agents:list"),
            ("/v1/admin/custom-agents/save", "custom-agents:save"),
            ("/v1/admin/custom-agents/delete", "custom-agents:delete"),
        ],
    },
    Feature {
        capability: ACP_REGISTRY_CAPABILITY,
        unsupported: "error.provider.registryUnavailable",
        rule: Rule::AdminAnyText,
        refused: 409,
        routes: &[
            ("/v1/admin/acp-registry/search", "acp-registry:search"),
            ("/v1/admin/acp-registry/installed", "acp-registry:installed"),
            ("/v1/admin/acp-registry/status", "acp-registry:status"),
            ("/v1/admin/acp-registry/install", "acp-registry:install"),
            ("/v1/admin/acp-registry/cancel", "acp-registry:cancel"),
            ("/v1/admin/acp-registry/remove", "acp-registry:remove"),
        ],
    },
    Feature {
        capability: HERMES_IMPORT_CAPABILITY,
        unsupported: "error.team.hermesImportUnsupported",
        rule: Rule::AdminAnyText,
        refused: 409,
        routes: &[
            ("/v1/hermes-import/read", "agent-import:read-hermes"),
            ("/v1/hermes-import/apply", "agent-import:apply-hermes"),
            ("/v1/hermes-import/discard", "agent-import:discard-hermes"),
        ],
    },
    Feature {
        capability: ROUTINE_RESULTS_CAPABILITY,
        unsupported: "error.team.routineResultsUnsupported",
        rule: Rule::Admin,
        refused: 400,
        routes: &[
            ("/v1/admin/routine-results/options", "routine-results:options"),
            ("/v1/admin/routine-results/destination", "routine-results:destination"),
            ("/v1/admin/routine-results/destination/update", "routine-results:set-destination"),
        ],
    },
];

fn features() -> impl Iterator<Item = &'static Feature> {
    FEATURES.iter().chain(connections::FEATURES)
}

impl Feature {
    fn by_person(&self) -> bool {
        matches!(self.rule, Rule::Member | Rule::NamedAdmin)
    }

    fn answered(&self, app: &dyn TeamAppCalls) -> bool {
        self.routes.iter().all(|(_, channel)| if self.by_person() { app.has_for_member(channel) } else { app.has(channel) })
    }
}

/// The names whose channels the app answers.
pub fn served(app: &dyn TeamAppCalls) -> Vec<&'static str> {
    let mut served: Vec<&str> =
        features().filter(|feature| feature.answered(app)).map(|feature| feature.capability).collect();
    if served.contains(&ROUTINE_RESULTS_CAPABILITY) {
        served.push(ROUTINE_RESULTS_WHATSAPP_CAPABILITY);
    }
    served
}

/// The routes; `None` when no route matches.
pub async fn route_features(
    request: &RouteRequest<'_>,
    app: Option<&Arc<dyn TeamAppCalls>>,
) -> Result<Option<RouteAnswer>, HttpError> {
    let found = features().find_map(|feature| {
        feature.routes.iter().find(|(path, _)| *path == request.path).map(|(_, channel)| (feature, *channel))
    });
    let Some((feature, channel)) = found.filter(|_| request.method == "POST") else { return Ok(None) };
    let Some(app) = app.filter(|app| request.has(feature.capability) && feature.answered(app.as_ref())) else {
        return Err(HttpError::new(400, text(feature.unsupported)));
    };
    if feature.rule != Rule::Member {
        require_admin(request)?;
    }
    let body = request.body()?;
    let payload = match channel {
        "leftover:overview" | "crm:overview" | "crm:settings" | "custom-agents:list" | "acp-registry:installed"
        | "acp-registry:status" | "routine-results:options" | "agent-import:read-hermes" => Value::Null,
        "acp-registry:search" => body.get("query").cloned().unwrap_or(Value::Null),
        "acp-registry:cancel" | "acp-registry:remove" => body.get("registryId").cloned().unwrap_or(Value::Null),
        "agent-import:discard-hermes" => body.get("token").cloned().unwrap_or(Value::Null),
        "password-managers:host-cancel" | "password-managers:host-disconnect" => {
            body.get("manager").cloned().unwrap_or(Value::Null)
        }
        _ => Value::Object(body),
    };
    let answer = if feature.by_person() {
        app.call_for(request.member, channel, payload).await
    } else {
        app.call(channel, payload).await
    };
    let answer = answer.map_err(|failure| match feature.rule {
        Rule::AdminAnyText => failure.any_text(feature.refused),
        _ => failure.own_text(feature.refused),
    })?;
    let answer = match channel {
        "crm:overview" => fitted_overview(answer)?,
        "crm:customers" => fitted_customers(answer)?,
        "crm:payments" | "crm:activity" => fitted(answer)?,
        "custom-agents:list" => wire_agents(&answer),
        "custom-agents:save" | "custom-agents:delete" => {
            json!({ "agents": wire_agents(&answer["agents"]), "restart": answer["restart"] })
        }
        "routine-results:options" => json!({ "connections": shown_connections(answer, platforms(request)) }),
        "routine-results:destination" | "routine-results:set-destination" => {
            let shown = is_shown(&answer, platforms(request));
            json!({ "destination": if shown { answer } else { Value::Null } })
        }
        // `null`: this computer has no Hermes agents.
        "agent-import:read-hermes" => answer,
        "agent-import:apply-hermes" => agent_import::with_new_agents(answer),
        _ if answer.is_null() => json!({}),
        _ => connections::wire(feature.capability, request.path, answer),
    };
    Ok(Some(RouteAnswer::Json(200, answer)))
}

fn bytes_of(value: &Value) -> usize {
    value.to_string().len()
}

/// `fitted(value)`: the answer goes to the other computer in one piece.
fn fitted(value: Value) -> Result<Value, HttpError> {
    if bytes_of(&value) > BODY_BUDGET {
        return Err(HttpError::new(413, text("error.crm.tooLargeToSend")));
    }
    Ok(value)
}

/// `cutToFrame(items, bytes)`: the first items of `value[key]` that fit, at least one.
fn cut_to_fit(value: &mut Value, key: &str) {
    let mut bytes = bytes_of(value);
    let Some(items) = value.get_mut(key).and_then(Value::as_array_mut) else { return };
    while items.len() > 1 && bytes > BODY_BUDGET {
        bytes -= items.pop().map_or(0, |item| bytes_of(&item) + 1);
    }
}

fn fitted_overview(mut overview: Value) -> Result<Value, HttpError> {
    cut_to_fit(&mut overview, "proposals");
    fitted(overview)
}

/// A page that was cut goes on after its last customer.
fn fitted_customers(mut page: Value) -> Result<Value, HttpError> {
    if bytes_of(&page) > BODY_BUDGET {
        cut_to_fit(&mut page, "customers");
        if let Some(last) = page["customers"].as_array().and_then(|customers| customers.last()) {
            page["next"] = last["number"].clone();
        }
    }
    fitted(page)
}

/// `wireCustomAgent` of each agent.
fn wire_agents(agents: &Value) -> Value {
    let wire = |agent: &Value| {
        json!({
            "id": agent["id"],
            "name": agent["name"],
            "command": agent["command"],
            "args": agent["args"],
            "envNames": agent["envNames"],
            "usagePrompt": agent["usagePrompt"],
            "resolvedCommand": agent["resolvedCommand"],
        })
    };
    agents.as_array().into_iter().flatten().map(wire).collect()
}

/// `ROUTINE_RESULTS_PLATFORMS`, or `ROUTINE_RESULTS_WHATSAPP_PLATFORMS` for an app that knows WhatsApp there.
fn platforms(request: &RouteRequest<'_>) -> &'static [&'static str] {
    let all = &["slack", "discord", "telegram", "whatsapp"];
    if request.has(ROUTINE_RESULTS_WHATSAPP_CAPABILITY) { all } else { &all[..3] }
}

fn is_shown(place: &Value, platforms: &[&str]) -> bool {
    place["platform"].as_str().is_some_and(|platform| platforms.contains(&platform))
}

fn shown_connections(connections: Value, platforms: &[&str]) -> Value {
    let Value::Array(mut connections) = connections else { return json!([]) };
    connections.retain(|connection| is_shown(connection, platforms));
    connections.truncate(CONNECTION_LIMIT);
    for connection in &mut connections {
        if let Some(places) = connection.get_mut("places").and_then(Value::as_array_mut) {
            places.truncate(PLACE_LIMIT);
        }
    }
    Value::Array(connections)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_customer_page_that_is_cut_goes_on_after_its_last_customer() {
        let customer = |number: usize| json!({ "number": number, "note": "x".repeat(BODY_BUDGET / 3) });
        let page = json!({ "customers": (1..=5).map(customer).collect::<Vec<_>>(), "next": 9 });
        let cut = fitted_customers(page).expect("a page");
        assert_eq!((cut["customers"].as_array().map(Vec::len), &cut["next"]), (Some(2), &json!(2)));
        let small = json!({ "customers": [{ "number": 1 }], "next": null });
        assert_eq!(fitted_customers(small.clone()).expect("a page"), small);
        let large = json!({ "customers": [{ "number": 1, "note": "x".repeat(BODY_BUDGET) }], "next": null });
        assert_eq!(fitted_customers(large).expect_err("too large").status, 413);
    }

    #[test]
    fn whatsapp_is_only_for_an_app_that_knows_it() {
        let connections = json!([{ "platform": "slack", "places": [] }, { "platform": "whatsapp", "places": [] }]);
        assert_eq!(shown_connections(connections.clone(), &["slack"]), json!([{ "platform": "slack", "places": [] }]));
        assert_eq!(shown_connections(connections.clone(), &["slack", "whatsapp"]), connections);
    }
}
