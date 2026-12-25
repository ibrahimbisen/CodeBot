//! The Stripe source of the CRM (src/backend/crm/crm-stripe.ts): a restricted key reads customers, subscriptions,
//! invoices and products, and each list page becomes a batch of source rows. Blocking: it runs on a blocking thread.
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Map, Value};

use super::contract::LIMIT_AMOUNT_MINOR;
use super::source_store::{SourceBatch, SourceCustomer, SourcePayment, SourcePlan};
use super::store::{Clock, CrmError, CrmFail};
use crate::error::ChannelError;
use crate::js::{iso_string, local_date};
use crate::sql::Fail;
use crate::text::crm as texts;

pub const STRIPE_VERSION: &str = "2025-03-31.basil";
const TIMEOUT: Duration = Duration::from_secs(30);
const PAGE: usize = 100;
const RESOURCES: [&str; 4] = ["customers", "invoices", "subscriptions", "products"];
const DEFAULT_API_BASE: &str = "https://api.stripe.com";

/// Why a source call failed: a `SourceFailure` code, an error of the CRM tables (or another throw), or the stop of
/// the app (the fiber is interrupted in the TypeScript code).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullFail {
    Source(&'static str),
    Crm(CrmFail),
    Stopped,
}

impl From<CrmFail> for PullFail {
    fn from(fail: CrmFail) -> Self {
        PullFail::Crm(fail)
    }
}

type Pull<T> = Result<T, PullFail>;

/// `SourceAccount`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceAccount {
    pub test_mode: bool,
    pub account_label: String,
}

/// `stripeSource(options)`.
pub struct Stripe {
    api_base: String,
    agent: ureq::Agent,
    clock: Clock,
    stopped: Arc<AtomicBool>,
}

impl Stripe {
    /// `apiBase`: `CODEBOT_DEV_STRIPE_API_BASE` in a development app, else `https://api.stripe.com`.
    pub fn new(api_base: Option<String>, clock: Clock, stopped: Arc<AtomicBool>) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .tls_config(codebot_tls::for_ureq())
            .timeout_global(Some(TIMEOUT))
            .build()
            .into();
        Self { api_base: api_base.unwrap_or_else(|| DEFAULT_API_BASE.to_owned()), agent, clock, stopped }
    }

    /// `get(key, path, schema, params)` before the schema: the body of a 2xx answer, `None` for 404.
    fn get(&self, key: &str, path: &str, params: &[(&str, String)]) -> Pull<Option<Value>> {
        if self.stopped.load(Ordering::SeqCst) {
            return Err(PullFail::Stopped);
        }
        let network = PullFail::Source("network");
        let mut url = url::Url::parse(&self.api_base).and_then(|base| base.join(path)).map_err(|_| network.clone())?;
        if !params.is_empty() {
            let mut query = url.query_pairs_mut();
            for (name, value) in params {
                query.append_pair(name, value);
            }
        }
        let mut response = self
            .agent
            .get(url.as_str())
            .header("Authorization", &format!("Bearer {key}"))
            .header("Stripe-Version", STRIPE_VERSION)
            .call()
            .map_err(|_| network.clone())?;
        let status = response.status().as_u16();
        let body = if (200..=299).contains(&status) {
            let text = response.body_mut().with_config().limit(u64::MAX).read_to_string().map_err(|_| network.clone())?;
            Some(serde_json::from_str::<Value>(&text).map_err(|_| network)?)
        } else {
            None
        };
        match status {
            404 => Ok(None),
            401 => Err(PullFail::Source("invalid-key")),
            403 => Err(PullFail::Source("permission")),
            429 => Err(PullFail::Source("rate-limited")),
            200..=299 => Ok(body),
            _ => Err(PullFail::Source("stripe")),
        }
    }

    /// `get` with a schema: `decode` gives `None` when the body does not match it.
    fn get_as<T>(
        &self,
        key: &str,
        path: &str,
        params: &[(&str, String)],
        decode: impl Fn(&Value) -> Option<T>,
    ) -> Pull<Option<T>> {
        match self.get(key, path, params)? {
            None => Ok(None),
            Some(body) => decode(&body).map(Some).ok_or(PullFail::Source("stripe")),
        }
    }

    /// `pages(key, path, item, params, page)`.
    fn pages<T>(
        &self,
        key: &str,
        path: &str,
        params: &[(&str, String)],
        item: impl Fn(&Value) -> Option<T>,
        id_of: impl Fn(&T) -> String,
        page: &mut dyn FnMut(Vec<T>) -> Pull<()>,
    ) -> Pull<()> {
        let mut after: Option<String> = None;
        loop {
            let mut query: Vec<(&str, String)> = params.to_vec();
            query.push(("limit", PAGE.to_string()));
            if let Some(after) = &after {
                query.push(("starting_after", after.clone()));
            }
            let Some((data, has_more)) = self.get_as(key, path, &query, |body| list(body, &item))? else {
                return Ok(());
            };
            let last = data.last().map(&id_of);
            page(data)?;
            match last {
                Some(last) if has_more => after = Some(last),
                _ => return Ok(()),
            }
        }
    }

    fn account(&self, key: &str) -> Pull<Option<Account>> {
        match self.get_as(key, "/v1/account", &[], decode_account) {
            Err(PullFail::Source("permission")) => Ok(None),
            other => other,
        }
    }

    /// `check(key)`.
    pub fn check(&self, key: &str) -> Pull<SourceAccount> {
        if key.starts_with("sk_") {
            return Err(PullFail::Crm(Fail::Expected(CrmError::refused(texts::SOURCE_SECRET_KEY))));
        }
        let mode = restricted_mode(key).ok_or(PullFail::Source("invalid-key"))?;
        for resource in RESOURCES {
            self.get_as(key, &format!("/v1/{resource}"), &[("limit", "1".to_owned())], |body| list(body, |_| Some(())))?;
        }
        let account = self.account(key)?;
        let label = account
            .as_ref()
            .and_then(|account| account.display_name.clone().filter(|name| !name.is_empty()))
            .or_else(|| account.as_ref().and_then(|account| account.business_name.clone()).filter(|name| !name.is_empty()))
            .unwrap_or_default();
        Ok(SourceAccount { test_mode: mode == "test", account_label: label })
    }

    /// `open(key)`.
    pub fn open(&self, key: &str) -> Pull<Session<'_>> {
        let settings = self.account(key)?;
        let fallback = settings.and_then(|account| account.default_currency).map_or_else(|| "USD".to_owned(), |c| c.to_uppercase());
        Ok(Session { stripe: self, key: key.to_owned(), fallback, customers: HashMap::new(), products: HashMap::new() })
    }
}

/// `^rk_(live|test)_[A-Za-z0-9]+$`.
fn restricted_mode(key: &str) -> Option<&'static str> {
    let (mode, rest) = match key.strip_prefix("rk_live_") {
        Some(rest) => ("live", rest),
        None => ("test", key.strip_prefix("rk_test_")?),
    };
    (!rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(mode)
}

/// `encodeURIComponent(text)`.
fn encode_component(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `Math.round`.
fn js_round(value: f64) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let floor = value.floor();
    if value - floor >= 0.5 { floor + 1.0 } else { floor }
}

/// `minor(amount, currency)`.
fn minor(amount: f64, currency: &str) -> f64 {
    let value = if matches!(currency, "ISK" | "UGX") { js_round(amount / 100.0) } else { amount };
    // `clamp` keeps a NaN, as `Math.min(Math.max(0, NaN), limit)` does.
    js_round(value).clamp(0.0, LIMIT_AMOUNT_MINOR)
}

/// `every(interval, count)`.
fn every(interval: &str, count: f64) -> Option<&'static str> {
    let months = match interval {
        "year" => count * 12.0,
        "month" => count,
        _ => 0.0,
    };
    if months == 1.0 {
        Some("month")
    } else if months == 3.0 {
        Some("quarter")
    } else if months == 12.0 {
        Some("year")
    } else {
        None
    }
}

/// The time value of `new Date(seconds * 1000)`; `None` is an invalid date.
fn time_of(seconds: f64) -> Option<i64> {
    let ms = seconds * 1000.0;
    (ms.is_finite() && ms.abs() <= 8.64e15).then(|| ms.trunc() as i64)
}

/// `day(seconds)`: the local date (`NaN-NaN-NaN` for an invalid date, as JavaScript writes it).
fn day(seconds: f64) -> String {
    time_of(seconds).map_or_else(|| "NaN-NaN-NaN".to_owned(), local_date)
}

// ---------------------------------------------------------------------------------------------------------------
// The schemas of crm-stripe.ts. Each decoder gives `None` when the value does not match.

fn object(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

fn string(map: &Map<String, Value>, key: &str) -> Option<String> {
    map.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn number(map: &Map<String, Value>, key: &str) -> Option<f64> {
    map.get(key).and_then(Value::as_f64)
}

/// `Schema.optional(Schema.NullOr(Schema.String))`.
fn text_field(map: &Map<String, Value>, key: &str) -> Option<Option<String>> {
    match map.get(key) {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(text)) => Some(Some(text.clone())),
        _ => None,
    }
}

/// `Schema.optional(Schema.NullOr(Schema.Number))`.
fn seconds_field(map: &Map<String, Value>, key: &str) -> Option<Option<f64>> {
    match map.get(key) {
        None | Some(Value::Null) => Some(None),
        Some(Value::Number(number)) => Some(number.as_f64()),
        _ => None,
    }
}

/// `Schema.optional(Schema.NullOr(Schema.Struct(...)))`.
fn nullable_object<'v>(map: &'v Map<String, Value>, key: &str) -> Option<Option<&'v Map<String, Value>>> {
    match map.get(key) {
        None | Some(Value::Null) => Some(None),
        Some(Value::Object(inner)) => Some(Some(inner)),
        _ => None,
    }
}

/// `Customer`.
#[derive(Debug, Clone, Default)]
struct Customer {
    id: String,
    deleted: bool,
    name: Option<String>,
    email: Option<String>,
    phone: Option<String>,
    currency: Option<String>,
}

fn decode_customer(value: &Value) -> Option<Customer> {
    let map = object(value)?;
    let deleted = match map.get("deleted") {
        None => false,
        Some(Value::Bool(deleted)) => *deleted,
        Some(_) => return None,
    };
    Some(Customer {
        id: string(map, "id")?,
        deleted,
        name: text_field(map, "name")?,
        email: text_field(map, "email")?,
        phone: text_field(map, "phone")?,
        currency: text_field(map, "currency")?,
    })
}

#[derive(Debug, Clone)]
enum CustomerRef {
    Id(String),
    Object(Customer),
}

/// `CustomerRef`: `Schema.Union([Schema.String, Customer])`.
fn decode_customer_ref(value: &Value) -> Option<CustomerRef> {
    match value {
        Value::String(id) => Some(CustomerRef::Id(id.clone())),
        other => decode_customer(other).map(CustomerRef::Object),
    }
}

#[derive(Debug, Clone)]
enum ProductRef {
    Id(String),
    Object(Option<String>),
}

#[derive(Debug, Clone)]
struct Recurring {
    interval: String,
    interval_count: f64,
    usage_type: Option<String>,
}

#[derive(Debug, Clone)]
struct Price {
    nickname: Option<String>,
    unit_amount: Option<f64>,
    product: ProductRef,
    recurring: Option<Recurring>,
}

fn decode_price(value: &Value) -> Option<Price> {
    let map = object(value)?;
    let product = match map.get("product")? {
        Value::String(id) => ProductRef::Id(id.clone()),
        Value::Object(product) => {
            string(product, "id")?;
            ProductRef::Object(text_field(product, "name")?)
        }
        _ => return None,
    };
    let recurring = match nullable_object(map, "recurring")? {
        None => None,
        Some(recurring) => Some(Recurring {
            interval: string(recurring, "interval")?,
            interval_count: number(recurring, "interval_count")?,
            usage_type: text_field(recurring, "usage_type")?,
        }),
    };
    Some(Price {
        nickname: text_field(map, "nickname")?,
        unit_amount: seconds_field(map, "unit_amount")?,
        product,
        recurring,
    })
}

#[derive(Debug, Clone)]
struct Subscription {
    id: String,
    status: String,
    customer: CustomerRef,
    currency: String,
    start_date: f64,
    ended_at: Option<f64>,
    cancel_at: Option<f64>,
    canceled_at: Option<f64>,
    items: Vec<(Price, Option<f64>)>,
}

fn decode_subscription(value: &Value) -> Option<Subscription> {
    let map = object(value)?;
    let items = object(map.get("items")?)?;
    let data = items.get("data")?.as_array()?;
    let items = data
        .iter()
        .map(|item| {
            let item = object(item)?;
            Some((decode_price(item.get("price")?)?, seconds_field(item, "quantity")?))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Subscription {
        id: string(map, "id")?,
        status: string(map, "status")?,
        customer: decode_customer_ref(map.get("customer")?)?,
        currency: string(map, "currency")?,
        start_date: number(map, "start_date")?,
        ended_at: seconds_field(map, "ended_at")?,
        cancel_at: seconds_field(map, "cancel_at")?,
        canceled_at: seconds_field(map, "canceled_at")?,
        items,
    })
}

#[derive(Debug, Clone)]
struct Invoice {
    id: String,
    number: Option<String>,
    status: Option<String>,
    customer: Option<CustomerRef>,
    currency: String,
    amount_due: f64,
    amount_paid: f64,
    due_date: Option<f64>,
    created: f64,
    paid_at: Option<f64>,
    subscription: Option<String>,
}

fn decode_invoice(value: &Value) -> Option<Invoice> {
    let map = object(value)?;
    let customer = match map.get("customer") {
        None | Some(Value::Null) => None,
        Some(customer) => Some(decode_customer_ref(customer)?),
    };
    let paid_at = match nullable_object(map, "status_transitions")? {
        None => None,
        Some(transitions) => seconds_field(transitions, "paid_at")?,
    };
    let subscription = match nullable_object(map, "parent")? {
        None => None,
        Some(parent) => match nullable_object(parent, "subscription_details")? {
            None => None,
            Some(details) => match details.get("subscription") {
                None | Some(Value::Null) => None,
                Some(Value::String(id)) => Some(id.clone()),
                Some(Value::Object(subscription)) => Some(string(subscription, "id")?),
                Some(_) => return None,
            },
        },
    };
    Some(Invoice {
        id: string(map, "id")?,
        number: text_field(map, "number")?,
        status: text_field(map, "status")?,
        customer,
        currency: string(map, "currency")?,
        amount_due: number(map, "amount_due")?,
        amount_paid: number(map, "amount_paid")?,
        due_date: seconds_field(map, "due_date")?,
        created: number(map, "created")?,
        paid_at,
        subscription,
    })
}

fn decode_product(value: &Value) -> Option<Option<String>> {
    let map = object(value)?;
    string(map, "id")?;
    text_field(map, "name")
}

#[derive(Debug, Clone)]
struct Account {
    default_currency: Option<String>,
    business_name: Option<String>,
    display_name: Option<String>,
}

fn decode_account(value: &Value) -> Option<Account> {
    let map = object(value)?;
    let business_name = match nullable_object(map, "business_profile")? {
        None => None,
        Some(profile) => text_field(profile, "name")?,
    };
    let display_name = match nullable_object(map, "settings")? {
        None => None,
        Some(settings) => match nullable_object(settings, "dashboard")? {
            None => None,
            Some(dashboard) => text_field(dashboard, "display_name")?,
        },
    };
    Some(Account { default_currency: text_field(map, "default_currency")?, business_name, display_name })
}

/// `list(item)`: `{ data, has_more }`.
fn list<T>(body: &Value, item: impl Fn(&Value) -> Option<T>) -> Option<(Vec<T>, bool)> {
    let map = object(body)?;
    let data = map.get("data")?.as_array()?.iter().map(item).collect::<Option<Vec<T>>>()?;
    Some((data, map.get("has_more")?.as_bool()?))
}

/// The session of one sync (`SourceSession`), with its customer and product caches.
pub struct Session<'s> {
    stripe: &'s Stripe,
    key: String,
    fallback: String,
    customers: HashMap<String, Option<Customer>>,
    products: HashMap<String, String>,
}

impl Session<'_> {
    fn customer_of(&mut self, reference: Option<&CustomerRef>) -> Pull<Option<Customer>> {
        match reference {
            None => Ok(None),
            Some(CustomerRef::Object(customer)) => Ok((!customer.deleted).then(|| customer.clone())),
            Some(CustomerRef::Id(id)) => {
                if let Some(known) = self.customers.get(id) {
                    return Ok(known.clone());
                }
                let path = format!("/v1/customers/{}", encode_component(id));
                let found = self.stripe.get_as(&self.key, &path, &[], decode_customer)?;
                let live = found.filter(|customer| !customer.deleted);
                self.customers.insert(id.clone(), live.clone());
                Ok(live)
            }
        }
    }

    fn source_customer(&self, customer: &Customer, currency: Option<&str>) -> SourceCustomer {
        SourceCustomer {
            reference: format!("stripe:{}", customer.id),
            external_id: customer.id.clone(),
            name: customer.name.clone().unwrap_or_default(),
            email: customer.email.clone().unwrap_or_default(),
            phone: customer.phone.clone().unwrap_or_default(),
            currency: customer
                .currency
                .as_ref()
                .map(|currency| currency.to_uppercase())
                .or_else(|| currency.map(str::to_owned))
                .unwrap_or_else(|| self.fallback.clone()),
        }
    }

    fn product_name(&mut self, product: &ProductRef) -> Pull<String> {
        match product {
            ProductRef::Object(name) => Ok(name.clone().unwrap_or_default()),
            ProductRef::Id(id) => {
                if let Some(known) = self.products.get(id) {
                    return Ok(known.clone());
                }
                let path = format!("/v1/products/{}", encode_component(id));
                let name = self.stripe.get_as(&self.key, &path, &[], decode_product)?.flatten().unwrap_or_default();
                self.products.insert(id.clone(), name.clone());
                Ok(name)
            }
        }
    }

    fn plan(&mut self, subscription: &Subscription) -> Pull<Option<SourcePlan>> {
        if subscription.status == "incomplete" || subscription.status == "incomplete_expired" {
            return Ok(None);
        }
        let Some(customer) = self.customer_of(Some(&subscription.customer))? else { return Ok(None) };
        let currency = subscription.currency.to_uppercase();
        let recurring = subscription.items.first().and_then(|(price, _)| price.recurring.clone());
        let mut names: Vec<String> = Vec::new();
        for (price, _) in &subscription.items {
            let nickname = crate::js::js_trim(price.nickname.as_deref().unwrap_or_default()).to_owned();
            let name =
                if nickname.is_empty() { crate::js::js_trim(&self.product_name(&price.product)?).to_owned() } else { nickname };
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
        let amount = subscription
            .items
            .iter()
            .filter(|(price, _)| price.recurring.as_ref().and_then(|recurring| recurring.usage_type.as_deref()) != Some("metered"))
            .fold(0.0, |sum, (price, quantity)| sum + price.unit_amount.unwrap_or(0.0) * quantity.unwrap_or(1.0));
        let starts_on = day(subscription.start_date);
        let end = subscription.ended_at.or(subscription.cancel_at).or(subscription.canceled_at);
        let ends_on = end.map(|end| {
            let end_day = day(end);
            if end_day < starts_on { starts_on.clone() } else { end_day }
        });
        let name = if names.is_empty() { subscription.id.clone() } else { names.join(" + ") };
        Ok(Some(SourcePlan {
            reference: format!("stripe:{}", subscription.id),
            customer: self.source_customer(&customer, Some(&currency)),
            name,
            amount_minor: minor(amount, &currency),
            currency,
            every: recurring.and_then(|recurring| every(&recurring.interval, recurring.interval_count)),
            starts_on,
            ends_on,
        }))
    }

    fn payment(&mut self, invoice: &Invoice) -> Pull<Option<SourcePayment>> {
        let status = invoice.status.as_deref();
        if !matches!(status, Some("open" | "paid" | "uncollectible" | "void")) {
            return Ok(None);
        }
        if invoice.amount_due == 0.0 && invoice.amount_paid == 0.0 {
            return Ok(None);
        }
        let currency = invoice.currency.to_uppercase();
        let removed = status == Some("void");
        let found = self.customer_of(invoice.customer.as_ref())?;
        let reference = match &invoice.customer {
            Some(CustomerRef::Id(id)) => Some(id.clone()),
            Some(CustomerRef::Object(customer)) => Some(customer.id.clone()),
            None => None,
        };
        let customer = match (found, reference) {
            (Some(found), _) => found,
            (None, Some(id)) if removed => Customer { id, ..Customer::default() },
            _ => return Ok(None),
        };
        let paid = status == Some("paid");
        let paid_at = if paid {
            let at = time_of(invoice.paid_at.unwrap_or(invoice.created)).and_then(iso_string);
            Some(at.ok_or_else(|| PullFail::Crm(Fail::Defect(ChannelError::plain("Invalid time value"))))?)
        } else {
            None
        };
        Ok(Some(SourcePayment {
            reference: format!("stripe:{}", invoice.id),
            customer: self.source_customer(&customer, Some(&currency)),
            plan_ref: invoice.subscription.as_ref().map(|id| format!("stripe:{id}")),
            label: invoice.number.clone().filter(|number| !number.is_empty()).unwrap_or_else(|| invoice.id.clone()),
            amount_minor: minor(if paid { invoice.amount_paid } else { invoice.amount_due }, &currency),
            currency,
            due_on: day(invoice.due_date.unwrap_or(invoice.created)),
            paid_at,
            removed,
        }))
    }

    fn batch(&mut self, customers: &[Customer], subscriptions: &[Subscription], invoices: &[Invoice]) -> Pull<SourceBatch> {
        let mut plans = Vec::new();
        for subscription in subscriptions {
            if let Some(plan) = self.plan(subscription)? {
                plans.push(plan);
            }
        }
        let mut payments = Vec::new();
        for invoice in invoices {
            if let Some(payment) = self.payment(invoice)? {
                payments.push(payment);
            }
        }
        let customers =
            customers.iter().filter(|customer| !customer.deleted).map(|customer| self.source_customer(customer, None)).collect();
        Ok(SourceBatch { customers, plans, payments })
    }

    /// `objects(refs)`.
    pub fn objects(&mut self, refs: &[String]) -> Pull<SourceBatch> {
        let mut subscriptions = Vec::new();
        let mut invoices = Vec::new();
        let expand = [("expand[]", "customer".to_owned())];
        for reference in refs {
            let id = reference.get("stripe:".len()..).unwrap_or_default();
            let path = encode_component(id);
            if id.starts_with("sub_") {
                let path = format!("/v1/subscriptions/{path}");
                if let Some(subscription) = self.stripe.get_as(&self.key, &path, &expand, decode_subscription)? {
                    subscriptions.push(subscription);
                }
            } else if id.starts_with("in_") {
                let path = format!("/v1/invoices/{path}");
                if let Some(invoice) = self.stripe.get_as(&self.key, &path, &expand, decode_invoice)? {
                    invoices.push(invoice);
                }
            }
        }
        self.batch(&[], &subscriptions, &invoices)
    }

    /// `list(page)`.
    pub fn list(&mut self, page: &mut dyn FnMut(SourceBatch) -> Pull<()>) -> Pull<()> {
        let stripe = self.stripe;
        let key = self.key.clone();
        let expand = ("expand[]", "data.customer".to_owned());
        for status in ["active", "past_due", "trialing"] {
            let params = [expand.clone(), ("status", status.to_owned())];
            stripe.pages(&key, "/v1/subscriptions", &params, decode_subscription, |item| item.id.clone(), &mut |data| {
                page(self.batch(&[], &data, &[])?)
            })?;
        }
        let since = ((stripe.clock)().div_euclid(1000) - 365 * 24 * 60 * 60).to_string();
        let invoice_params: [Vec<(&str, String)>; 3] = [
            vec![expand.clone(), ("status", "open".to_owned())],
            vec![expand.clone(), ("status", "uncollectible".to_owned())],
            vec![expand.clone(), ("status", "paid".to_owned()), ("created[gte]", since)],
        ];
        for params in invoice_params {
            stripe.pages(&key, "/v1/invoices", &params, decode_invoice, |item| item.id.clone(), &mut |data| {
                page(self.batch(&[], &[], &data)?)
            })?;
        }
        stripe.pages(&key, "/v1/customers", &[], decode_customer, |item| item.id.clone(), &mut |data| {
            page(self.batch(&data, &[], &[])?)
        })
    }
}

/// `FAILURE_TEXT[code]`.
pub fn failure_text(code: &str) -> &'static str {
    match code {
        "invalid-key" => texts::SOURCE_INVALID_KEY,
        "permission" => texts::SOURCE_PERMISSION,
        "rate-limited" => texts::SOURCE_RATE_LIMITED,
        "network" => texts::SOURCE_NETWORK,
        _ => texts::SOURCE_FAILED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_rules_follow_crm_stripe() {
        assert_eq!(restricted_mode("rk_test_abc123"), Some("test"));
        assert_eq!(restricted_mode("rk_live_A1"), Some("live"));
        assert_eq!(restricted_mode("rk_test_"), None);
        assert_eq!(restricted_mode("rk_test_a-b"), None);
        assert_eq!(encode_component("cus_1 /ä"), "cus_1%20%2F%C3%A4");
        assert_eq!(minor(1050.0, "ISK"), 11.0);
        assert_eq!(minor(-5.0, "USD"), 0.0);
        assert_eq!(minor(2.5, "USD"), 3.0);
        assert_eq!(every("month", 3.0), Some("quarter"));
        assert_eq!(every("year", 1.0), Some("year"));
        assert_eq!(every("week", 1.0), None);
        assert_eq!(day(f64::MAX), "NaN-NaN-NaN");
        assert_eq!(js_round(-2.5), -2.0);
        assert_eq!(js_round(0.49999999999999994), 0.0);
    }
}
