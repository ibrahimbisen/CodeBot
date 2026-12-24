//! The media steps' side of the services: the accounts' credits, the live model lists and prices (cached), and the
//! generation (`media-catalog.ts` and `workflowMedia*` of agent-service.ts).
use super::higgsfield_catalog::Plan as HiggsfieldPlan;
use super::sunra::Plan as SunraPlan;
use super::{MadeFile, MediaError, MediaRequest, Network, Service, SignIn, higgsfield, higgsfield_catalog, sunra};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

const CATALOG_TTL: Duration = Duration::from_secs(10 * 60);
const FAILED_TTL: Duration = Duration::from_secs(60);
const PRICE_TTL: Duration = Duration::from_secs(10 * 60);
const PRICE_ENTRIES: usize = 300;
const CATALOG_DEADLINE: Duration = Duration::from_secs(45);
const SHORT_DEADLINE: Duration = Duration::from_secs(20);
const CATALOG_MAX: usize = 1000;

#[derive(Debug, Clone)]
enum Plan {
    Sunra(SunraPlan),
    Higgsfield(HiggsfieldPlan),
}

#[derive(Clone)]
struct Listed {
    at: Instant,
    url: String,
    /// `None`: the list could not be read.
    entries: Option<Vec<(Value, Plan)>>,
}

#[derive(Default)]
struct Prices {
    kept: BTreeMap<String, (Instant, Duration, Option<f64>)>,
    order: VecDeque<String>,
}

pub struct MediaCatalog {
    network: Network,
    lists: [tokio::sync::Mutex<Option<Listed>>; 2],
    prices: Mutex<Prices>,
}

/// Two models of one name show their ids.
fn distinct_names(mut entries: Vec<(Value, Plan)>) -> Vec<(Value, Plan)> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for (model, _) in &entries {
        *seen.entry(model["name"].as_str().unwrap_or_default().to_owned()).or_default() += 1;
    }
    for (model, _) in &mut entries {
        let name = model["name"].as_str().unwrap_or_default().to_owned();
        if seen[&name] > 1 {
            let long: String = format!("{name} · {}", model["providerModel"].as_str().unwrap_or_default()).chars().take(160).collect();
            model["name"] = json!(long);
        }
    }
    entries
}

fn index(service: Service) -> usize {
    match service {
        Service::Sunra => 0,
        Service::Higgsfield => 1,
    }
}

/// The catalog of one service: its models, or `fallback` when the list could not be read (the caller shows the
/// built-in models then).
pub struct ServiceModels {
    pub models: Vec<Value>,
    pub fallback: bool,
}

impl MediaCatalog {
    pub fn new(network: Network) -> Self {
        Self { network, lists: Default::default(), prices: Mutex::default() }
    }

    async fn listed(&self, service: Service, sign_in: &SignIn) -> Listed {
        let mut slot = self.lists[index(service)].lock().await;
        if let Some(listed) = slot.as_ref()
            && listed.url == sign_in.url
            && listed.at.elapsed() < if listed.entries.is_some() { CATALOG_TTL } else { FAILED_TTL }
        {
            return listed.clone();
        }
        let read = async {
            Ok::<_, MediaError>(match service {
                Service::Sunra => sunra::list(&self.network, sign_in).await?.into_iter().map(|(model, plan)| (model, Plan::Sunra(plan))).collect::<Vec<_>>(),
                Service::Higgsfield => {
                    higgsfield::list(&self.network, sign_in).await?.into_iter().map(|(model, plan)| (model, Plan::Higgsfield(plan))).collect()
                }
            })
        };
        let entries = match tokio::time::timeout(CATALOG_DEADLINE, read).await.unwrap_or_else(|_| Err(service.timed_out())) {
            Ok(entries) if !entries.is_empty() => Some(distinct_names(entries)),
            Ok(_) => None,
            Err(error) => {
                tracing::warn!(service = service.id(), cause = error.key, "Could not read the media models.");
                None
            }
        };
        let listed = Listed { at: Instant::now(), url: sign_in.url.clone(), entries };
        *slot = Some(listed.clone());
        listed
    }

    /// The live list of a service the person is signed in to.
    pub async fn models(&self, service: Service, sign_in: &SignIn) -> ServiceModels {
        match self.listed(service, sign_in).await.entries {
            Some(entries) => ServiceModels { models: entries.into_iter().take(CATALOG_MAX).map(|(model, _)| model).collect(), fallback: false },
            None => ServiceModels { models: Vec::new(), fallback: true },
        }
    }

    async fn plan(&self, service: Service, sign_in: &SignIn, catalog_id: &str, model: &str, video: bool) -> Plan {
        let listed = self.listed(service, sign_in).await;
        let found = listed.entries.into_iter().flatten().find(|(entry, _)| entry["id"] == catalog_id).map(|(_, plan)| plan);
        found.unwrap_or_else(|| match service {
            Service::Sunra => Plan::Sunra(sunra::fixed_plan(video)),
            Service::Higgsfield => Plan::Higgsfield(higgsfield_catalog::fixed_plan(model, video)),
        })
    }

    pub async fn generate(&self, service: Service, sign_in: &SignIn, request: &MediaRequest) -> Result<MadeFile, MediaError> {
        match self.plan(service, sign_in, &request.catalog_id, &request.model, request.video).await {
            Plan::Sunra(plan) => sunra::generate(&self.network, sign_in, request, &plan).await,
            Plan::Higgsfield(plan) => higgsfield::generate(&self.network, sign_in, request, &plan).await,
        }
    }

    /// The account's credits (`WorkflowMediaCreditBalance`), `null` when the service did not say.
    pub async fn credits(&self, service: Service, sign_in: &SignIn) -> Value {
        let read = async {
            match service {
                Service::Sunra => sunra::credits(&self.network, sign_in).await,
                Service::Higgsfield => higgsfield::credits(&self.network, sign_in).await,
            }
        };
        match tokio::time::timeout(SHORT_DEADLINE, read).await.unwrap_or_else(|_| Err(service.timed_out())) {
            Ok(credits) => credits,
            Err(error) => {
                tracing::warn!(service = service.id(), cause = error.key, "Could not read the media credits.");
                Value::Null
            }
        }
    }

    /// The credits a request costs; `None` when the service gives no price. Kept for 10 minutes.
    pub async fn price(&self, service: Service, sign_in: &SignIn, video: bool, catalog_id: &str, model: &str, specs: &Value) -> Option<f64> {
        let key = json!([sign_in.url, catalog_id, video, specs["aspect"], specs["duration"], specs["resolution"], specs["transparent"], specs["options"]]).to_string();
        if let Some((at, ttl, price)) = self.prices.lock().unwrap_or_else(PoisonError::into_inner).kept.get(&key)
            && at.elapsed() < *ttl
        {
            return *price;
        }
        let plan = self.plan(service, sign_in, catalog_id, model, video).await;
        let read = async {
            match &plan {
                Plan::Sunra(plan) => sunra::price(&self.network, sign_in, video, model, specs, plan).await,
                Plan::Higgsfield(plan) => higgsfield::price(&self.network, sign_in, video, model, specs, plan).await,
            }
        };
        let (price, ttl) = match tokio::time::timeout(SHORT_DEADLINE, read).await.unwrap_or_else(|_| Err(service.timed_out())) {
            Ok(price) => (price, PRICE_TTL),
            Err(error) => {
                tracing::warn!(service = service.id(), cause = error.key, "Could not read the media price.");
                (None, FAILED_TTL)
            }
        };
        let mut prices = self.prices.lock().unwrap_or_else(PoisonError::into_inner);
        if prices.kept.insert(key.clone(), (Instant::now(), ttl, price)).is_none() {
            prices.order.push_back(key);
            if prices.order.len() > PRICE_ENTRIES
                && let Some(oldest) = prices.order.pop_front()
            {
                prices.kept.remove(&oldest);
            }
        }
        price
    }
}
