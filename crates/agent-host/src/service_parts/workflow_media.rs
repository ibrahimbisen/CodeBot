//! The media steps of the workflows that run on a service's credits (Sunra, Higgsfield): the signed-in accounts, their
//! credits, the live models, the price and the generation (`workflowMedia*` of agent-service.ts). The sign-in is the one
//! of the service's MCP server in Settings.
use std::sync::{Arc, LazyLock};

use codebot_mcp::media::{InputFile, MediaCatalog, MediaError, MediaRequest, Network, Service, SignIn};
use codebot_workflow_app::workflows::media::{price_request, with_fixed_models};
use futures_util::future::join_all;
use serde_json::{Value, json};

use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::texts::{Param, text_with};

/// `WORKFLOW_MEDIA_SERVICE_ACCOUNT_MAX` shared by the two services, and `..._NAME_MAX`.
const ACCOUNTS_PER_SERVICE: usize = 16;
const ACCOUNT_NAME_LIMIT: usize = 80;

static CATALOG: LazyLock<MediaCatalog> = LazyLock::new(|| MediaCatalog::new(Network::system()));

fn accounts(host: &AgentHost) -> Vec<(Service, SignIn)> {
    let gateway = super::mcp::gateway(host);
    Service::ALL
        .into_iter()
        .flat_map(|service| {
            gateway.service_sign_ins(service.host()).into_iter().take(ACCOUNTS_PER_SERVICE).map(move |sign_in| (service, sign_in))
        })
        .collect()
}

fn account_value(service: Service, sign_in: &SignIn) -> Value {
    let name = sign_in.name.as_ref().map(|name| name.chars().take(ACCOUNT_NAME_LIMIT).collect::<String>());
    json!({ "provider": service.id(), "id": sign_in.id, "name": name })
}

pub fn providers(host: &AgentHost) -> Value {
    let accounts = accounts(host);
    let has = |wanted: Service| accounts.iter().any(|(service, _)| *service == wanted);
    json!({
        "sunra": has(Service::Sunra),
        "higgsfield": has(Service::Higgsfield),
        "accounts": accounts.iter().map(|(service, sign_in)| account_value(*service, sign_in)).collect::<Vec<_>>(),
    })
}

/// `only`: the credits of this source's main account, without the list of accounts.
pub async fn credits(host: &AgentHost, only: Option<&str>) -> Value {
    if only == Some("codebot") {
        return json!({ "sunra": null, "higgsfield": null, "accounts": null });
    }
    let mut accounts = accounts(host);
    if let Some(only) = only {
        accounts.retain(|(service, _)| service.id() == only);
        accounts.truncate(1);
    }
    let listed: Vec<Value> = join_all(accounts.iter().map(async |(service, sign_in)| {
        let mut account = account_value(*service, sign_in);
        account["credits"] = CATALOG.credits(*service, sign_in).await;
        account
    }))
    .await;
    let first = |service: Service| {
        listed.iter().find(|account| account["provider"] == service.id()).map_or(Value::Null, |account| account["credits"].clone())
    };
    let (sunra, higgsfield) = (first(Service::Sunra), first(Service::Higgsfield));
    json!({ "sunra": sunra, "higgsfield": higgsfield, "accounts": if only.is_some() { Value::Null } else { Value::Array(listed) } })
}

/// The live models of each signed-in service; a service whose list could not be read shows the built-in models.
pub async fn catalog(host: &AgentHost, only: Option<&str>) -> Value {
    let accounts = accounts(host);
    let mains = Service::ALL
        .into_iter()
        .filter(|service| only.is_none_or(|only| service.id() == only))
        .filter_map(|service| accounts.iter().find(|(of, _)| *of == service));
    let lists = join_all(mains.map(async |(service, sign_in)| (*service, CATALOG.models(*service, sign_in).await))).await;
    let mut models = Vec::new();
    let mut fallback = Vec::new();
    for (service, list) in lists {
        if list.fallback {
            fallback.push(service.id());
        }
        models.extend(list.models);
    }
    with_fixed_models(json!({ "models": models, "fallback": fallback }))
}

/// `request`: `WorkflowMediaPriceRequest`. The price is of the specs that the step would run with.
pub async fn price(host: &AgentHost, request: &Value) -> Value {
    let none = json!({ "credits": null });
    let model = request["model"].as_str().unwrap_or_default();
    let Some(service) = Service::ALL.into_iter().find(|service| model.starts_with(&format!("{}-", service.id()))) else {
        return none;
    };
    let Some(asked) = price_request(request, &catalog(host, Some(service.id())).await) else { return none };
    let Some((_, sign_in)) = accounts(host).into_iter().find(|(of, _)| *of == service) else { return none };
    let text = |key: &str| asked[key].as_str().unwrap_or_default();
    let video = text("kind") == "video";
    let price = CATALOG.price(service, &sign_in, video, text("model"), text("providerModel"), &asked["specs"]).await;
    json!({ "credits": price })
}

fn media_error(error: MediaError) -> AgentError {
    match error.reason {
        Some(reason) => AgentError::new(text_with(error.key, &[("reason", Param::Text(&reason))])),
        None => AgentError::text(error.key),
    }
}

/// A media step on Sunra or Higgsfield: the made file becomes an attachment; the answer is its id.
pub async fn generate(host: &Arc<AgentHost>, service: Service, input: &Value) -> AgentResult<String> {
    let text = |key: &str| input[key].as_str().unwrap_or_default().to_owned();
    let account = input["account"].as_str();
    // The accounts of a service come with the main account first.
    let sign_in = accounts(host)
        .into_iter()
        .find(|(of, sign_in)| *of == service && account.is_none_or(|id| sign_in.id == id))
        .map(|(_, sign_in)| sign_in);
    let Some(sign_in) = sign_in else {
        return Err(match (account, service) {
            (Some(_), _) => {
                let name = if service == Service::Sunra { "Sunra" } else { "Higgsfield" };
                AgentError::new(text_with("error.provider.accountNotFound", &[("provider", Param::Text(name))]))
            }
            (None, Service::Sunra) => AgentError::text("error.workflow.sunraSignIn"),
            (None, Service::Higgsfield) => AgentError::text("error.workflow.higgsfieldSignIn"),
        });
    };
    let mut files = Vec::new();
    for image in input["images"].as_array().into_iter().flatten() {
        let role = image["role"].as_str().unwrap_or_default();
        // Sunra takes pictures only.
        if role == "file" && service == Service::Sunra {
            continue;
        }
        let id = image["attachmentId"].as_str().unwrap_or_default();
        let file = crate::mailbox::service::resolve_attachment(host, id)
            .await
            .ok()
            .flatten()
            .ok_or_else(|| AgentError::text("error.workflow.mediaInputMissing"))?;
        let field = |key: &str| file[key].as_str().unwrap_or_default().to_owned();
        files.push(InputFile { role: role.to_owned(), path: field("path"), mime_type: field("mimeType") });
    }
    let video = text("kind") == "video";
    let request = MediaRequest {
        video,
        model: text("model"),
        catalog_id: text("catalogId"),
        prompt: text("prompt"),
        specs: input["specs"].clone(),
        files,
    };
    let made = CATALOG.generate(service, &sign_in, &request).await.map_err(|error| {
        tracing::warn!(service = service.id(), cause = error.key, "Could not make workflow media.");
        media_error(error)
    })?;
    let kind = if video { "video" } else { "image" };
    let file = crate::mailbox::files::GeneratedInput {
        bytes: Some(made.bytes),
        kind: Some(kind.into()),
        name: Some(format!("generated-{kind}.{}", made.extension)),
        mime_type: Some(made.mime_type),
        ..crate::mailbox::files::GeneratedInput::default()
    };
    let stored = host
        .mailbox()
        .store_generated_attachment(file, crate::mailbox::Io::Spawn)
        .await
        .map_err(|_| AgentError::text("error.workflow.mediaFailed"))?;
    stored["id"].as_str().map(str::to_owned).ok_or_else(|| AgentError::text("error.workflow.mediaFailed"))
}
