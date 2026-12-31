//! The relay ingress (`relay::RelayIngress`, the port of `src/main/signal-ingress.ts`) against a local mock of the
//! signal service: its websocket, and on the same port its HTTP routes (the Discord API proxy and the Telegram
//! files). A local CONNECT proxy covers the proxy path. No real service is called.
mod common;
mod relay_support;

use async_trait::async_trait;
use codebot_messaging::discord::api::{DiscordApiRequest, DiscordDelivery, DiscordUploadFile};
use codebot_messaging::ingress::Ingress;
use codebot_messaging::relay::{
    Bootstrap, DeliveryHandler, GithubDelivery, GithubHandler, HostAccess, IngressChange,
    RelayAccount, RelayIngress, RelayTimings, RouteTicket,
};
use codebot_messaging::types::{
    AdapterError, IngressAnswer, IngressDelivery, IngressState, Platform, SlackDeliveryKind,
};
use common::{Reply, wait_for};
use futures_util::future::BoxFuture;
use relay_support::Signal;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn timings() -> RelayTimings {
    RelayTimings {
        backoff_start: Duration::from_millis(50),
        backoff_limit: Duration::from_millis(400),
        ping_interval: Duration::from_secs(600),
        pong_timeout: Duration::from_secs(10),
        ready_timeout: Duration::from_secs(10),
        discord_session_wait: Duration::from_secs(3),
        discord_call_timeout: Duration::from_secs(5),
        telegram_ready_timeout: Duration::from_secs(3),
        telegram_call_timeout: Duration::from_secs(3),
        delivery_retry_start: Duration::from_millis(50),
        delivery_retry_limit: Duration::from_millis(100),
        delivery_retry_time: Duration::from_millis(1_000),
    }
}

struct Account {
    signal_url: String,
    host: Mutex<HostAccess>,
    tickets: AtomicUsize,
    ticket_fails: AtomicBool,
    webhook_fails: AtomicBool,
    github_fails: AtomicBool,
    slack_ids: Mutex<Option<Vec<String>>>,
    telegram_route: Mutex<Option<RouteTicket>>,
    queue_key: Mutex<Option<String>>,
    sealed: Mutex<HashMap<String, (Duration, Value)>>,
    proxy_rules: Mutex<String>,
    log: Mutex<Vec<String>>,
}

impl Account {
    fn new(signal_url: &str) -> Arc<Self> {
        Arc::new(Self {
            signal_url: signal_url.to_string(),
            host: Mutex::new(HostAccess {
                host_id: Some("host-1".into()),
                signed_in: true,
            }),
            tickets: AtomicUsize::new(0),
            ticket_fails: AtomicBool::new(false),
            webhook_fails: AtomicBool::new(false),
            github_fails: AtomicBool::new(false),
            slack_ids: Mutex::new(None),
            telegram_route: Mutex::new(Some(RouteTicket {
                ticket: "telegram-ticket".into(),
                ids: Some(vec!["-100".into()]),
            })),
            queue_key: Mutex::new(None),
            sealed: Mutex::default(),
            proxy_rules: Mutex::new("DIRECT".into()),
            log: Mutex::default(),
        })
    }

    fn note(&self, entry: String) {
        self.log.lock().unwrap().push(entry);
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

#[async_trait]
impl RelayAccount for Account {
    async fn host(&self) -> Result<HostAccess, String> {
        Ok(self.host.lock().unwrap().clone())
    }
    async fn ticket(&self, host_id: &str) -> Result<Bootstrap, String> {
        self.note(format!("ticket {host_id}"));
        if self.ticket_fails.load(Ordering::SeqCst) {
            return Err("refused".into());
        }
        let number = self.tickets.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(Bootstrap {
            ticket: format!("ticket-{number}"),
            signal_url: self.signal_url.clone(),
        })
    }
    async fn slack_route(&self, _host_id: &str) -> Result<RouteTicket, String> {
        Ok(RouteTicket {
            ticket: "slack-ticket".into(),
            ids: self.slack_ids.lock().unwrap().clone(),
        })
    }
    async fn discord_route(&self, _host_id: &str) -> Result<String, String> {
        Ok("discord-ticket".into())
    }
    async fn webhook_route(&self, host_id: &str) -> Result<String, String> {
        self.note(format!("webhookRoute {host_id}"));
        if self.webhook_fails.load(Ordering::SeqCst) {
            return Err("refused".into());
        }
        Ok("webhook-ticket".into())
    }
    async fn github_route(&self, host_id: &str) -> Result<String, String> {
        self.note(format!("githubRoute {host_id}"));
        if self.github_fails.load(Ordering::SeqCst) {
            return Err("refused".into());
        }
        Ok("github-ticket".into())
    }
    async fn telegram_route(&self, _host_id: &str) -> Option<RouteTicket> {
        self.telegram_route.lock().unwrap().clone()
    }
    async fn queue_key(&self) -> Option<String> {
        self.note("queueKey".into());
        self.queue_key.lock().unwrap().clone()
    }
    async fn open_queued(&self, host_id: &str, sealed: &str) -> Option<Value> {
        self.note(format!("open {host_id} {sealed}"));
        let entry = self.sealed.lock().unwrap().get(sealed).cloned();
        let (delay, value) = entry?;
        tokio::time::sleep(delay).await;
        Some(value)
    }
    async fn resolve_proxy(&self, url: &str) -> String {
        self.note(format!("proxy {url}"));
        self.proxy_rules.lock().unwrap().clone()
    }
}

type Seen = Arc<Mutex<Vec<(String, IngressDelivery, bool)>>>;

fn recorder(answer: IngressAnswer) -> (DeliveryHandler, Seen) {
    let seen: Seen = Arc::default();
    let log = Arc::clone(&seen);
    let handler: DeliveryHandler = Arc::new(move |route, delivery, queued| {
        log.lock().unwrap().push((route, delivery, queued));
        let answer = answer.clone();
        Box::pin(async move { answer })
    });
    (handler, seen)
}

fn states(
    ingress: &RelayIngress,
) -> (
    Arc<Mutex<Vec<IngressState>>>,
    codebot_messaging::ingress::Release,
) {
    let states: Arc<Mutex<Vec<IngressState>>> = Arc::default();
    let log = Arc::clone(&states);
    let release = ingress.on_state(Arc::new(move |state| log.lock().unwrap().push(state)));
    (states, release)
}

fn slack_delivery(request_id: &str, team: &str, body: &str) -> Value {
    json!({"type": "slack-delivery", "version": 1, "requestId": request_id, "teamId": team, "kind": "events", "retryNum": null, "retryReason": null, "bodyBase64": codebot_messaging::relay::protocol::encode_base64(body.as_bytes())})
}

async fn online(ingress: &RelayIngress) {
    assert!(
        wait_for(|| ingress.state() == IngressState::Online).await,
        "the ingress comes online"
    );
}

#[tokio::test]
async fn holds_open_the_socket_with_the_route_tickets() {
    let mut signal = Signal::plain().await;
    let account = Account::new(&signal.url);
    *account.slack_ids.lock().unwrap() = Some(vec!["T1".into()]);
    let ingress = RelayIngress::with_timings(account.clone(), timings());
    let (states, _states) = states(&ingress);
    let routes: Arc<Mutex<Vec<Option<Vec<String>>>>> = Arc::default();
    let log = Arc::clone(&routes);
    let _routes = ingress.on_linked_routes(
        Platform::Slack,
        Arc::new(move |ids| {
            log.lock().unwrap().push(ids.map(|ids| {
                let mut ids: Vec<String> = ids.iter().cloned().collect();
                ids.sort();
                ids
            }));
        }),
    );
    assert_eq!(ingress.state(), IngressState::Unavailable);

    let hold = ingress.acquire(Platform::Slack);
    let mut peer = signal.peer().await;
    assert_eq!(
        peer.frame().await,
        json!({"type": "hello", "version": 1, "peer": "ingress", "token": "ticket-1", "slackRoute": "slack-ticket", "webhookFormats": ["standard-webhooks"]})
    );
    assert_eq!(ingress.state(), IngressState::Connecting);
    peer.ready(&[]).await;
    online(&ingress).await;
    assert_eq!(*routes.lock().unwrap(), vec![Some(vec!["T1".to_string()])]);
    assert_eq!(
        account.log(),
        vec![
            "ticket host-1".to_string(),
            format!("proxy {}", signal.url.replacen("ws", "http", 1)),
            "queueKey".to_string(),
        ]
    );
    // The routes come at once to a listener that joins later.
    let late: Arc<Mutex<usize>> = Arc::default();
    let count = Arc::clone(&late);
    let _late = ingress.on_linked_routes(
        Platform::Slack,
        Arc::new(move |ids| {
            assert!(ids.is_some_and(|ids| ids.contains("T1")));
            *count.lock().unwrap() += 1;
        }),
    );
    assert_eq!(*late.lock().unwrap(), 1);

    drop(hold);
    assert_eq!(peer.end().await, Some(1000));
    assert_eq!(ingress.state(), IngressState::Unavailable);
    assert_eq!(
        *states.lock().unwrap(),
        vec![
            IngressState::Connecting,
            IngressState::Online,
            IngressState::Unavailable
        ]
    );
    assert!(
        signal.quiet(Duration::from_millis(300)).await,
        "no new socket after the last hold"
    );
}

#[tokio::test]
async fn a_new_platform_opens_the_socket_again_with_its_ticket() {
    let mut signal = Signal::plain().await;
    let account = Account::new(&signal.url);
    let ingress = RelayIngress::with_timings(account.clone(), timings());
    let _slack = ingress.acquire(Platform::Slack);
    let mut first = signal.peer().await;
    first.frame().await;
    first.ready(&[]).await;
    online(&ingress).await;

    let _discord = ingress.acquire(Platform::Discord);
    assert_eq!(first.end().await, Some(1000));
    let mut second = signal.peer().await;
    let hello = second.frame().await;
    assert_eq!(hello["token"], json!("ticket-2"));
    assert_eq!(hello["slackRoute"], json!("slack-ticket"));
    assert_eq!(hello["discordRoute"], json!("discord-ticket"));
    second.ready(&[]).await;
    online(&ingress).await;

    // A second hold of a platform that is already held changes nothing.
    let _more = ingress.acquire(Platform::Slack);
    assert!(second.silent(Duration::from_millis(300)).await);
    assert!(signal.quiet(Duration::from_millis(10)).await);
}

#[tokio::test]
async fn slack_deliveries_reach_the_handler_and_the_answer_goes_back() {
    let mut signal = Signal::plain().await;
    let ingress = RelayIngress::with_timings(Account::new(&signal.url), timings());
    let (handler, seen) = recorder(IngressAnswer {
        status: 200,
        content_type: Some("application/json".into()),
        body: Some("{\"ok\":true}".into()),
    });
    ingress.handle(Some(handler));
    let _hold = ingress.acquire(Platform::Slack);
    let mut peer = signal.peer().await;
    peer.frame().await;
    peer.ready(&[]).await;
    online(&ingress).await;

    let body = codebot_messaging::relay::protocol::encode_base64(b"payload=1");
    peer.send(json!({"type": "slack-delivery", "version": 1, "requestId": "q1", "teamId": "T1", "kind": "interactivity", "retryNum": 2, "retryReason": "http_timeout", "bodyBase64": body}))
        .await;
    assert_eq!(
        peer.frame().await,
        json!({"type": "slack-delivery-result", "version": 1, "requestId": "q1", "status": 200, "contentType": "application/json", "body": "{\"ok\":true}"})
    );
    assert_eq!(
        seen.lock().unwrap().clone(),
        vec![(
            "T1".to_string(),
            IngressDelivery::Slack {
                kind: SlackDeliveryKind::Interactivity,
                retry_num: Some(2),
                body: b"payload=1".to_vec()
            },
            false
        )]
    );

    // No handler: Slack hears 503.
    ingress.handle(None);
    peer.send(slack_delivery("q2", "T1", "{}")).await;
    assert_eq!(
        peer.frame().await,
        json!({"type": "slack-delivery-result", "version": 1, "requestId": "q2", "status": 503})
    );
}

#[tokio::test]
async fn webhook_and_github_deliveries_without_a_handler_are_answered_503() {
    let mut signal = Signal::plain().await;
    let ingress = RelayIngress::with_timings(Account::new(&signal.url), timings());
    let _hold = ingress.acquire(Platform::Slack);
    let mut peer = signal.peer().await;
    peer.frame().await;
    peer.ready(&[]).await;
    online(&ingress).await;
    peer.send(json!({"type": "webhook-delivery", "version": 1, "requestId": "w1", "routeId": "r1", "timestamp": "1", "deliveryId": "d1", "signature": format!("sha256={}", "0".repeat(64)), "bodyBase64": ""}))
        .await;
    assert_eq!(
        peer.frame().await,
        json!({"type": "webhook-delivery-result", "version": 1, "requestId": "w1", "status": 503})
    );
    peer.send(json!({"type": "github-delivery", "version": 1, "requestId": "g1", "event": "push", "deliveryId": "d-1", "bodyBase64": ""}))
        .await;
    assert_eq!(
        peer.frame().await,
        json!({"type": "github-delivery-result", "version": 1, "requestId": "g1", "status": 503})
    );
}

/// The GitHub handler of these tests: its deliveries answer 202; it keeps the times without GitHub it hears.
struct GithubLog(Arc<Mutex<Vec<(u64, u64)>>>);

impl GithubHandler for GithubLog {
    fn deliver(&self, _delivery: GithubDelivery) -> BoxFuture<'static, u16> {
        Box::pin(async { 202 })
    }
    fn offline(&self, from: u64, to: u64) -> BoxFuture<'static, ()> {
        self.0.lock().unwrap().push((from, to));
        Box::pin(async {})
    }
}

fn now_ms() -> u64 {
    u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

#[tokio::test]
async fn webhook_and_github_routes_ride_the_one_socket_and_say_when_they_are_ready() {
    let mut signal = Signal::plain().await;
    let account = Account::new(&signal.url);
    let ingress = RelayIngress::with_timings(account.clone(), timings());
    let changes: Arc<Mutex<Vec<IngressChange>>> = Arc::default();
    let log = Arc::clone(&changes);
    let _changes = ingress.on_change(Arc::new(move |change| log.lock().unwrap().push(change)));
    let offline: Arc<Mutex<Vec<(u64, u64)>>> = Arc::default();
    ingress.handle_github(Some(Arc::new(GithubLog(Arc::clone(&offline)))));
    // The webhook routes alone open the socket with their ticket.
    let webhooks = ingress.acquire_webhooks();
    let mut peer = signal.peer().await;
    let hello = peer.frame().await;
    assert_eq!(hello["webhookRoute"], json!("webhook-ticket"));
    assert_eq!(hello.get("githubRoute"), None);
    assert_eq!(hello["webhookFormats"], json!(["standard-webhooks"]));
    assert!(account.log().contains(&"webhookRoute host-1".to_string()));
    peer.ready(&[]).await;
    online(&ingress).await;
    assert!(!ingress.webhook_ready());
    peer.send(json!({"type": "webhook-ready", "version": 1})).await;
    assert!(wait_for(|| ingress.webhook_ready()).await);
    assert!(ingress.snapshot().webhook_ready);
    // GitHub too: the socket opens again with both tickets; nothing is ready on the new one yet.
    let github = ingress.acquire_github();
    assert!(!ingress.webhook_ready());
    assert_eq!(peer.end().await, Some(1000));
    let mut peer = signal.peer().await;
    let hello = peer.frame().await;
    assert_eq!(hello["webhookRoute"], json!("webhook-ticket"));
    assert_eq!(hello["githubRoute"], json!("github-ticket"));
    peer.ready(&[]).await;
    online(&ingress).await;
    peer.send(json!({"type": "github-ready", "version": 1})).await;
    assert!(wait_for(|| ingress.github_ready()).await);
    // Ready, then not: the route went down while held, and the handler hears for how long once it is back.
    let before = now_ms();
    peer.close(1012).await;
    assert!(wait_for(|| !ingress.github_ready()).await);
    let mut peer = signal.peer().await;
    peer.frame().await;
    peer.ready(&[]).await;
    online(&ingress).await;
    assert!(offline.lock().unwrap().is_empty());
    peer.send(json!({"type": "github-ready", "version": 1})).await;
    assert!(wait_for(|| !offline.lock().unwrap().is_empty()).await);
    let (from, to) = offline.lock().unwrap()[0];
    assert!(before <= from && from <= to && to <= now_ms(), "{from} {to}");
    let seen = changes.lock().unwrap().clone();
    let readiness: Vec<&IngressChange> = seen
        .iter()
        .filter(|change| matches!(change, IngressChange::WebhookReady | IngressChange::GithubReady))
        .collect();
    // Webhooks: ready, down (the GitHub hold's reconnect); GitHub: ready, down (the close), ready.
    assert_eq!(
        readiness,
        [
            &IngressChange::WebhookReady,
            &IngressChange::WebhookReady,
            &IngressChange::GithubReady,
            &IngressChange::GithubReady,
            &IngressChange::GithubReady
        ]
    );
    drop(webhooks);
    drop(github);
    assert_eq!(peer.end().await, Some(1000));
    assert_eq!(offline.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn the_time_without_github_from_before_reaches_the_handler_once() {
    let mut signal = Signal::plain().await;
    let ingress = RelayIngress::with_timings(Account::new(&signal.url), timings());
    let offline: Arc<Mutex<Vec<(u64, u64)>>> = Arc::default();
    ingress.handle_github(Some(Arc::new(GithubLog(Arc::clone(&offline)))));
    // Without a GitHub hold, there is no one to tell.
    ingress.github_lost_since(500);
    let github = ingress.acquire_github();
    // Lost since 2000 (the core restarted), then a hold that knew an earlier time: the earlier one counts.
    ingress.github_lost_since(2000);
    ingress.github_lost_since(1000);
    ingress.github_lost_since(3000);
    let mut peer = signal.peer().await;
    peer.frame().await;
    peer.ready(&[]).await;
    online(&ingress).await;
    assert!(offline.lock().unwrap().is_empty());
    peer.send(json!({"type": "github-ready", "version": 1})).await;
    assert!(wait_for(|| !offline.lock().unwrap().is_empty()).await);
    let (from, to) = offline.lock().unwrap()[0];
    assert_eq!(from, 1000);
    assert!(to >= now_ms() - 5_000);
    // On a ready route, the time goes to the handler at once.
    ingress.github_lost_since(4000);
    assert!(wait_for(|| offline.lock().unwrap().len() == 2).await);
    assert_eq!(offline.lock().unwrap()[1].0, 4000);
    // Once only: a later github-ready has nothing to tell.
    peer.send(json!({"type": "github-ready", "version": 1})).await;
    assert!(peer.silent(Duration::from_millis(200)).await);
    assert_eq!(offline.lock().unwrap().len(), 2);
    // Let go of GitHub: the time is forgotten, as `#githubLostAt` is.
    drop(github);
    assert_eq!(peer.end().await, Some(1000));
    let _again = ingress.acquire_github();
    ingress.handle_github(Some(Arc::new(GithubLog(Arc::clone(&offline)))));
    let mut peer = signal.peer().await;
    peer.frame().await;
    peer.ready(&[]).await;
    online(&ingress).await;
    peer.send(json!({"type": "github-ready", "version": 1})).await;
    assert!(wait_for(|| ingress.github_ready()).await);
    assert!(peer.silent(Duration::from_millis(200)).await);
    assert_eq!(offline.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn the_discord_api_goes_through_the_relay_with_the_session() {
    let mut signal = Signal::start(|request| {
        let body = request.json();
        let op = if request
            .header("content-type")
            .is_some_and(|value| value.starts_with("multipart/form-data"))
        {
            "upload".to_string()
        } else {
            body["op"].as_str().unwrap_or_default().to_string()
        };
        match op.as_str() {
            "listRoles" => Reply::json(200, json!({"roles": [{"id": "r1", "name": "Ops"}]})),
            "member" => Reply::json(404, json!({"error": {"code": "unknown_guild"}})),
            "listChannels" => Reply::json(
                429,
                json!({"error": {"code": "rate_limited", "retryAfterMs": 1500}}),
            ),
            "channel" => Reply::bytes(500, b"oops"),
            "deleteMessage" => Reply::bytes(200, b"not json"),
            "upload" => Reply::json(200, json!({"messageId": "m9"})),
            _ => Reply::json(400, json!({"error": {"code": "invalid_request"}})),
        }
    })
    .await;
    let ingress = RelayIngress::with_timings(Account::new(&signal.url), timings());
    let guilds: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let log = Arc::clone(&guilds);
    let _guilds = ingress.on_discord_routes(Arc::new(move |ids| {
        let mut ids: Vec<String> = ids.iter().cloned().collect();
        ids.sort();
        log.lock().unwrap().push(ids);
    }));
    let _hold = ingress.acquire(Platform::Discord);
    let mut peer = signal.peer().await;
    assert_eq!(peer.frame().await["discordRoute"], json!("discord-ticket"));
    peer.ready(&[]).await;
    online(&ingress).await;
    peer.send(json!({"type": "discord-session", "version": 1, "token": "session-1", "guilds": ["g1", "g2"]}))
        .await;
    assert!(wait_for(|| !guilds.lock().unwrap().is_empty()).await);
    assert_eq!(
        *guilds.lock().unwrap(),
        vec![vec!["g1".to_string(), "g2".to_string()]]
    );

    let api = ingress.discord();
    let roles = api
        .call(
            DiscordApiRequest::ListRoles {
                guild_id: "g1".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(roles, json!({"roles": [{"id": "r1", "name": "Ops"}]}));
    let request = signal.requests().pop().unwrap();
    assert_eq!(
        (request.method.as_str(), request.path.as_str()),
        ("POST", "/v1/discord/api")
    );
    assert_eq!(request.header("authorization"), Some("Bearer session-1"));
    assert_eq!(request.header("content-type"), Some("application/json"));
    assert_eq!(request.json(), json!({"op": "listRoles", "guildId": "g1"}));

    // The relay no longer routes the guild: it leaves the linked list.
    let refused = api
        .call(
            DiscordApiRequest::Member {
                guild_id: "g2".into(),
                user_id: "u1".into(),
            },
            None,
        )
        .await;
    assert_eq!(
        refused,
        Err(AdapterError::Discord {
            op: "member".into(),
            code: "unknown_guild".into(),
            retry_after_ms: None
        })
    );
    assert_eq!(
        guilds.lock().unwrap().last().unwrap(),
        &vec!["g1".to_string()]
    );

    let limited = api
        .call(
            DiscordApiRequest::ListChannels {
                guild_id: "g1".into(),
            },
            None,
        )
        .await;
    assert_eq!(
        limited,
        Err(AdapterError::Discord {
            op: "listChannels".into(),
            code: "rate_limited".into(),
            retry_after_ms: Some(1500)
        })
    );
    let failed = api
        .call(
            DiscordApiRequest::Channel {
                guild_id: "g1".into(),
                channel_id: "c1".into(),
            },
            None,
        )
        .await;
    assert!(matches!(failed, Err(AdapterError::Discord { code, .. }) if code == "http_500"));
    let invalid = api
        .call(
            DiscordApiRequest::DeleteMessage {
                guild_id: "g1".into(),
                channel_id: "c1".into(),
                message_id: "m1".into(),
            },
            None,
        )
        .await;
    assert!(matches!(invalid, Err(AdapterError::Discord { code, .. }) if code == "invalid_answer"));

    let uploaded = api
        .call(
            DiscordApiRequest::Upload {
                guild_id: "g1".into(),
                channel_id: "c1".into(),
                reply_to: None,
                filename: "notes.txt".into(),
                content: None,
            },
            Some(DiscordUploadFile {
                bytes: b"hello".to_vec(),
                mime_type: "text/plain".into(),
            }),
        )
        .await
        .unwrap();
    assert_eq!(uploaded, json!({"messageId": "m9"}));
    let upload = signal.requests().pop().unwrap();
    let text = upload.text();
    assert!(text.contains("name=\"request\"\r\n\r\n{\"op\":\"upload\",\"guildId\":\"g1\""));
    assert!(
        text.contains("name=\"file\"; filename=\"file\"\r\nContent-Type: text/plain\r\n\r\nhello")
    );
}

#[tokio::test]
async fn discord_calls_wait_for_the_session() {
    let mut signal = Signal::start(|_| Reply::json(200, json!({"roles": []}))).await;
    let mut quick = timings();
    quick.discord_session_wait = Duration::from_millis(300);
    let ingress = RelayIngress::with_timings(Account::new(&signal.url), quick);
    let api = ingress.discord();
    let request = || DiscordApiRequest::ListRoles {
        guild_id: "g1".into(),
    };
    // Nobody holds Discord: no session, no wait.
    assert!(
        matches!(api.call(request(), None).await, Err(AdapterError::Discord { code, .. }) if code == "unavailable")
    );

    let _hold = ingress.acquire(Platform::Discord);
    let mut peer = signal.peer().await;
    peer.frame().await;
    peer.ready(&[]).await;
    online(&ingress).await;
    // No session within the wait.
    assert!(
        matches!(api.call(request(), None).await, Err(AdapterError::Discord { code, .. }) if code == "unavailable")
    );
    // The session comes while the call waits.
    let waiting = tokio::spawn({
        let api = ingress.discord();
        async move { api.call(request(), None).await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    peer.send(json!({"type": "discord-session", "version": 1, "token": "s", "guilds": ["g1"]}))
        .await;
    assert_eq!(waiting.await.unwrap(), Ok(json!({"roles": []})));
}

#[tokio::test]
async fn telegram_calls_go_over_the_socket() {
    let mut signal = Signal::plain().await;
    let ingress = RelayIngress::with_timings(Account::new(&signal.url), timings());
    let gateway = ingress.telegram();
    let _hold = ingress.acquire(Platform::Telegram);
    let mut peer = signal.peer().await;
    assert_eq!(
        peer.frame().await["telegramRoute"],
        json!("telegram-ticket")
    );
    assert!(!gateway.available());
    peer.ready(&["telegram"]).await;
    online(&ingress).await;
    assert!(gateway.available());

    let call = tokio::spawn({
        let gateway = ingress.telegram();
        async move {
            gateway
                .call("12", "sendMessage", json!({"chat_id": -100, "text": "hi"}))
                .await
        }
    });
    let frame = peer.frame().await;
    assert_eq!(frame["type"], json!("telegram-call"));
    assert_eq!(frame["botId"], json!("12"));
    assert_eq!(frame["method"], json!("sendMessage"));
    assert_eq!(frame["params"], json!({"chat_id": -100, "text": "hi"}));
    let request_id = frame["requestId"].as_str().unwrap().to_string();
    assert_eq!(request_id.len(), 32);
    peer.send(json!({"type": "telegram-call-result", "version": 1, "requestId": request_id, "ok": true, "result": {"messageId": 5}}))
        .await;
    assert_eq!(call.await.unwrap().unwrap().message_id, Some(5));

    let refused = tokio::spawn({
        let gateway = ingress.telegram();
        async move {
            gateway
                .call(
                    "12",
                    "deleteMessage",
                    json!({"chat_id": -100, "message_id": 5}),
                )
                .await
        }
    });
    let frame = peer.frame().await;
    peer.send(json!({"type": "telegram-call-result", "version": 1, "requestId": frame["requestId"], "ok": false, "errorCode": 429, "description": "Too Many Requests", "retryAfter": 3}))
        .await;
    assert_eq!(
        refused.await.unwrap(),
        Err(AdapterError::Telegram {
            error_code: 429,
            description: "Too Many Requests".into(),
            retry_after: Some(3)
        })
    );

    // No answer: the call times out.
    let started = tokio::time::Instant::now();
    let unanswered = gateway.call("12", "getMe", json!({})).await;
    assert_eq!(
        unanswered,
        Err(AdapterError::Telegram {
            error_code: 504,
            description: "timeout".into(),
            retry_after: None
        })
    );
    assert!(started.elapsed() >= Duration::from_secs(3));
    peer.frame().await;

    // The socket ends while a call waits: it ends as relay_unavailable.
    let cut = tokio::spawn({
        let gateway = ingress.telegram();
        async move { gateway.call("12", "getMe", json!({})).await }
    });
    peer.frame().await;
    drop(peer);
    assert!(
        matches!(cut.await.unwrap(), Err(AdapterError::Telegram { error_code: 503, description, .. }) if description == "relay_unavailable")
    );
}

#[tokio::test]
async fn telegram_calls_need_the_telegram_capability() {
    let mut signal = Signal::plain().await;
    let mut quick = timings();
    quick.telegram_ready_timeout = Duration::from_millis(300);
    let ingress = RelayIngress::with_timings(Account::new(&signal.url), quick);
    let gateway = ingress.telegram();
    // Not connected: the call waits for the socket, then gives up.
    assert!(matches!(
        gateway.call("1", "getMe", json!({})).await,
        Err(AdapterError::Telegram {
            error_code: 503,
            ..
        })
    ));

    let _hold = ingress.acquire(Platform::Telegram);
    let mut peer = signal.peer().await;
    peer.frame().await;
    // A call that starts while the socket connects goes out once it is ready.
    let early = tokio::spawn({
        let gateway = ingress.telegram();
        async move { gateway.call("1", "getMe", json!({})).await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    peer.ready(&["telegram"]).await;
    let frame = peer.frame().await;
    peer.send(json!({"type": "telegram-call-result", "version": 1, "requestId": frame["requestId"], "ok": true, "result": {"botId": "1", "username": "codebot_bot"}}))
        .await;
    assert_eq!(
        early.await.unwrap().unwrap().username.as_deref(),
        Some("codebot_bot")
    );

    // Online without the capability: refused at once.
    let _discord = ingress.acquire(Platform::Discord);
    let mut second = signal.peer().await;
    second.frame().await;
    second.ready(&[]).await;
    online(&ingress).await;
    assert!(!gateway.available());
    let started = tokio::time::Instant::now();
    assert!(matches!(
        gateway.call("1", "getMe", json!({})).await,
        Err(AdapterError::Telegram {
            error_code: 503,
            ..
        })
    ));
    assert!(started.elapsed() < Duration::from_millis(250));
}

#[tokio::test]
async fn telegram_deliveries_and_newly_linked_chats() {
    let mut signal = Signal::plain().await;
    let ingress = RelayIngress::with_timings(Account::new(&signal.url), timings());
    let (handler, seen) = recorder(IngressAnswer::OK);
    ingress.handle(Some(handler));
    let routes: Arc<Mutex<Vec<Option<Vec<String>>>>> = Arc::default();
    let log = Arc::clone(&routes);
    let _routes = ingress.on_linked_routes(
        Platform::Telegram,
        Arc::new(move |ids| {
            log.lock()
                .unwrap()
                .push(ids.map(|ids| ids.iter().cloned().collect()));
        }),
    );
    let _hold = ingress.acquire(Platform::Telegram);
    let mut peer = signal.peer().await;
    peer.frame().await;
    peer.ready(&["telegram"]).await;
    online(&ingress).await;
    assert_eq!(
        *routes.lock().unwrap(),
        vec![Some(vec!["-100".to_string()])]
    );

    let update = codebot_messaging::relay::protocol::encode_base64(b"{\"update_id\":1}");
    peer.send(json!({"type": "telegram-delivery", "version": 1, "botId": "12", "chatId": "-200", "bodyBase64": update, "linked": true}))
        .await;
    assert!(wait_for(|| !seen.lock().unwrap().is_empty()).await);
    assert_eq!(
        seen.lock().unwrap()[0],
        (
            "-200".to_string(),
            IngressDelivery::Telegram {
                bot_id: "12".into(),
                body: b"{\"update_id\":1}".to_vec(),
                linked: true
            },
            false
        )
    );
    // The new chat joins the linked list; the listeners hear of it with the next socket, as in TypeScript.
    let snapshot = ingress.snapshot();
    assert_eq!(
        snapshot.telegram_routes,
        Some(vec!["-100".to_string(), "-200".to_string()])
    );
    assert!(snapshot.telegram);
    assert_eq!(routes.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn queued_deliveries_open_in_order_and_are_acknowledged() {
    let mut signal = Signal::plain().await;
    let account = Account::new(&signal.url);
    *account.queue_key.lock().unwrap() = Some("public-key".into());
    {
        let mut sealed = account.sealed.lock().unwrap();
        sealed.insert(
            "sealed1".into(),
            (
                Duration::from_millis(200),
                slack_delivery("x1", "T1", "one"),
            ),
        );
        sealed.insert(
            "sealed2".into(),
            (Duration::ZERO, slack_delivery("x2", "T1", "two")),
        );
        sealed.insert(
            "sealed3".into(),
            (
                Duration::ZERO,
                json!({"type": "discord-delivery", "version": 1, "guildId": "g1", "delivery": {"kind": "removed"}}),
            ),
        );
        // A frame that is not a delivery is not taken from the queue.
        sealed.insert(
            "sealed4".into(),
            (
                Duration::ZERO,
                json!({"type": "webhook-ready", "version": 1}),
            ),
        );
    }
    let ingress = RelayIngress::with_timings(account.clone(), timings());
    let (handler, seen) = recorder(IngressAnswer::OK);
    ingress.handle(Some(handler));
    let _hold = ingress.acquire(Platform::Slack);
    let mut peer = signal.peer().await;
    assert_eq!(peer.frame().await["queueKey"], json!("public-key"));
    peer.ready(&["ingress-queue"]).await;
    online(&ingress).await;
    assert!(ingress.queue_ready());

    for (id, sealed) in [
        ("q1", "sealed1"),
        ("q2", "sealed2"),
        ("q3", "unknown"),
        ("q4", "sealed3"),
        ("q5", "sealed4"),
    ] {
        peer.send(json!({"type": "queued-delivery", "version": 1, "id": id, "sealed": sealed}))
            .await;
    }
    let mut acks = HashSet::new();
    for _ in 0..5 {
        let frame = peer.frame().await;
        assert_eq!(
            frame["type"],
            json!("queued-delivery-ack"),
            "only acks, no Slack results: {frame}"
        );
        acks.insert(frame["id"].as_str().unwrap().to_string());
    }
    assert_eq!(
        acks,
        ["q1", "q2", "q3", "q4", "q5"]
            .into_iter()
            .map(String::from)
            .collect()
    );
    let seen = seen.lock().unwrap().clone();
    let slack: Vec<(String, Vec<u8>, bool)> = seen
        .iter()
        .filter_map(|(route, delivery, queued)| match delivery {
            IngressDelivery::Slack { body, .. } => Some((route.clone(), body.clone(), *queued)),
            _ => None,
        })
        .collect();
    assert_eq!(
        slack,
        vec![
            ("T1".to_string(), b"one".to_vec(), true),
            ("T1".to_string(), b"two".to_vec(), true)
        ],
        "the slow first one still comes first"
    );
    assert!(seen.iter().any(|(route, delivery, queued)| route == "g1"
        && *delivery == IngressDelivery::Discord(DiscordDelivery::Removed)
        && *queued));
    assert_eq!(seen.len(), 3);
    assert!(account.log().contains(&"open host-1 unknown".to_string()));
}

struct QueuedCase {
    peer: relay_support::Peer,
    seen: Seen,
    ingress: RelayIngress,
    _hold: codebot_messaging::ingress::Release,
    _signal: Signal,
}

async fn one_queued_delivery(answers: Vec<u16>) -> QueuedCase {
    let mut signal = Signal::plain().await;
    let account = Account::new(&signal.url);
    *account.queue_key.lock().unwrap() = Some("public-key".into());
    account.sealed.lock().unwrap().insert(
        "sealed1".into(),
        (Duration::ZERO, slack_delivery("x1", "T1", "one")),
    );
    let ingress = RelayIngress::with_timings(account, timings());
    let seen: Seen = Arc::default();
    let log = Arc::clone(&seen);
    ingress.handle(Some(Arc::new(move |route, delivery, queued| {
        let mut log = log.lock().unwrap();
        let status = answers[log.len().min(answers.len() - 1)];
        log.push((route, delivery, queued));
        Box::pin(async move { IngressAnswer::status(status) })
    })));
    let hold = ingress.acquire(Platform::Slack);
    let mut peer = signal.peer().await;
    peer.frame().await;
    peer.ready(&["ingress-queue"]).await;
    online(&ingress).await;
    peer.send(json!({"type": "queued-delivery", "version": 1, "id": "q1", "sealed": "sealed1"}))
        .await;
    QueuedCase {
        peer,
        seen,
        ingress,
        _hold: hold,
        _signal: signal,
    }
}

#[tokio::test]
async fn a_queued_delivery_is_acknowledged_after_a_later_try_took_it() {
    let mut case = one_queued_delivery(vec![503, 503, 200]).await;
    assert_eq!(case.peer.frame().await["id"], json!("q1"));
    assert_eq!(case.seen.lock().unwrap().len(), 3);
    case.ingress.dispose();
}

#[tokio::test]
async fn a_queued_delivery_that_nothing_takes_is_not_acknowledged() {
    let mut case = one_queued_delivery(vec![503]).await;
    case.peer.send(json!({"type": "queued-delivery", "version": 1, "id": "q1", "sealed": "sealed1"}))
        .await;
    assert!(case.peer.silent(Duration::from_millis(1_500)).await);
    let tries = case.seen.lock().unwrap().len();
    assert!((2..20).contains(&tries), "{tries}");
    case.ingress.dispose();
}

#[tokio::test]
async fn queued_deliveries_are_not_acknowledged_without_the_capability() {
    let mut signal = Signal::plain().await;
    let account = Account::new(&signal.url);
    *account.queue_key.lock().unwrap() = Some("public-key".into());
    account.sealed.lock().unwrap().insert(
        "sealed1".into(),
        (Duration::ZERO, slack_delivery("x1", "T1", "one")),
    );
    let ingress = RelayIngress::with_timings(account.clone(), timings());
    let (handler, seen) = recorder(IngressAnswer::OK);
    ingress.handle(Some(handler));
    let _hold = ingress.acquire(Platform::Slack);
    let mut peer = signal.peer().await;
    peer.frame().await;
    peer.ready(&[]).await;
    online(&ingress).await;
    assert!(!ingress.queue_ready());
    peer.send(json!({"type": "queued-delivery", "version": 1, "id": "q1", "sealed": "sealed1"}))
        .await;
    assert!(wait_for(|| seen.lock().unwrap().len() == 1).await);
    assert!(peer.silent(Duration::from_millis(300)).await);
}

#[tokio::test]
async fn a_socket_without_ready_ends_and_opens_again() {
    let mut signal = Signal::plain().await;
    let mut quick = timings();
    quick.ready_timeout = Duration::from_millis(300);
    let ingress = RelayIngress::with_timings(Account::new(&signal.url), quick);
    let (states, _states) = states(&ingress);
    let _hold = ingress.acquire(Platform::Slack);
    let mut first = signal.peer().await;
    assert_eq!(first.frame().await["token"], json!("ticket-1"));
    // No ready: the client ends the connection without a close frame.
    assert_eq!(first.end().await, None);
    let mut second = signal.peer().await;
    assert_eq!(second.frame().await["token"], json!("ticket-2"));
    second.ready(&[]).await;
    online(&ingress).await;
    assert_eq!(
        *states.lock().unwrap(),
        vec![
            IngressState::Connecting,
            IngressState::Unavailable,
            IngressState::Connecting,
            IngressState::Online
        ]
    );
}

#[tokio::test]
async fn a_socket_that_stops_answering_pings_ends() {
    let mut signal = Signal::plain().await;
    let mut quick = timings();
    quick.ping_interval = Duration::from_millis(150);
    quick.pong_timeout = Duration::from_millis(150);
    let ingress = RelayIngress::with_timings(Account::new(&signal.url), quick);
    let _hold = ingress.acquire(Platform::Slack);
    let mut first = signal.peer().await;
    first.frame().await;
    first.ready(&[]).await;
    online(&ingress).await;
    // While the peer reads, its pongs keep the socket.
    assert!(first.silent(Duration::from_millis(700)).await);
    assert_eq!(ingress.state(), IngressState::Online);
    assert!(signal.quiet(Duration::from_millis(10)).await);
    // A peer that stops reading sends no pong: the socket ends and a new one opens.
    let mut second = signal.peer().await;
    let hello = second.frame().await;
    assert_eq!(hello["token"], json!("ticket-2"));
    drop(first);
}

#[tokio::test]
async fn signed_out_and_no_host_wait_and_try_again() {
    let mut signal = Signal::plain().await;
    let account = Account::new(&signal.url);
    *account.host.lock().unwrap() = HostAccess {
        host_id: Some("host-1".into()),
        signed_in: false,
    };
    let ingress = RelayIngress::with_timings(account.clone(), timings());
    let _hold = ingress.acquire(Platform::Slack);
    assert!(wait_for(|| ingress.state() == IngressState::SignedOut).await);
    *account.host.lock().unwrap() = HostAccess {
        host_id: None,
        signed_in: true,
    };
    assert!(wait_for(|| ingress.state() == IngressState::NoHost).await);
    *account.host.lock().unwrap() = HostAccess {
        host_id: Some("host-1".into()),
        signed_in: true,
    };
    let mut peer = signal.peer().await;
    peer.frame().await;
    peer.ready(&[]).await;
    online(&ingress).await;
}

#[tokio::test]
async fn refused_tickets_wait_and_try_again() {
    let mut signal = Signal::plain().await;
    let account = Account::new(&signal.url);
    account.ticket_fails.store(true, Ordering::SeqCst);
    let ingress = RelayIngress::with_timings(account.clone(), timings());
    let (states, _states) = states(&ingress);
    let _hold = ingress.acquire(Platform::Slack);
    assert!(
        wait_for(|| account
            .log()
            .iter()
            .filter(|entry| entry.starts_with("ticket"))
            .count()
            >= 2)
        .await
    );
    assert!(
        states
            .lock()
            .unwrap()
            .starts_with(&[IngressState::Connecting, IngressState::Unavailable])
    );
    account.ticket_fails.store(false, Ordering::SeqCst);
    let mut peer = signal.peer().await;
    peer.frame().await;
    peer.ready(&[]).await;
    online(&ingress).await;
}

#[tokio::test]
async fn a_broken_frame_closes_the_socket_and_an_unknown_one_is_ignored() {
    let mut signal = Signal::plain().await;
    let ingress = RelayIngress::with_timings(Account::new(&signal.url), timings());
    let _hold = ingress.acquire(Platform::Slack);
    let mut first = signal.peer().await;
    first.frame().await;
    first.ready(&[]).await;
    online(&ingress).await;
    first
        .send(json!({"type": "a-new-frame", "version": 1}))
        .await;
    assert!(first.silent(Duration::from_millis(200)).await);
    assert_eq!(ingress.state(), IngressState::Online);
    first
        .send(json!({"type": "slack-delivery", "version": 1}))
        .await;
    assert_eq!(first.end().await, Some(1002));
    let mut second = signal.peer().await;
    assert_eq!(second.frame().await["token"], json!("ticket-2"));
}

#[tokio::test]
async fn a_close_from_the_service_is_answered_and_the_socket_opens_again() {
    let mut signal = Signal::plain().await;
    let ingress = RelayIngress::with_timings(Account::new(&signal.url), timings());
    let _hold = ingress.acquire(Platform::Slack);
    let mut first = signal.peer().await;
    first.frame().await;
    first.ready(&[]).await;
    online(&ingress).await;
    first.close(1012).await;
    // As `ws`: the close frame is answered (with its code) before the connection ends.
    assert_eq!(first.end().await, Some(1012));
    let mut second = signal.peer().await;
    assert_eq!(second.frame().await["token"], json!("ticket-2"));
}

#[tokio::test]
async fn a_missing_telegram_ticket_is_asked_for_again() {
    let mut signal = Signal::plain().await;
    let account = Account::new(&signal.url);
    *account.telegram_route.lock().unwrap() = None;
    let ingress = RelayIngress::with_timings(account.clone(), timings());
    let _slack = ingress.acquire(Platform::Slack);
    let mut first = signal.peer().await;
    first.frame().await;
    first.ready(&[]).await;
    online(&ingress).await;
    let _telegram = ingress.acquire(Platform::Telegram);
    assert_eq!(first.end().await, Some(1000));
    let mut second = signal.peer().await;
    let hello = second.frame().await;
    assert!(hello.get("telegramRoute").is_none());
    *account.telegram_route.lock().unwrap() = Some(RouteTicket {
        ticket: "telegram-later".into(),
        ids: None,
    });
    second.ready(&["telegram"]).await;
    // Ready without the Telegram ticket: the socket opens again after the Telegram backoff.
    assert_eq!(second.end().await, Some(1000));
    let mut third = signal.peer().await;
    assert_eq!(
        third.frame().await["telegramRoute"],
        json!("telegram-later")
    );
}

#[tokio::test]
async fn telegram_files_go_over_http() {
    let mut signal = Signal::start(|request| match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/v1/telegram/files/tok%2F1") => Reply::bytes(200, b"file-bytes"),
        ("GET", "/v1/telegram/files/big") => Reply::bytes(200, b"0123456789"),
        ("GET", "/v1/telegram/files/gone") => Reply::bytes(404, b""),
        ("POST", "/v1/telegram/uploads/up") => Reply::json(200, json!({"ok": true, "messageId": 77})),
        ("POST", "/v1/telegram/uploads/refused") => Reply::json(
            400,
            json!({"ok": false, "errorCode": 400, "description": "Bad Request: chat not found", "retryAfter": 2}),
        ),
        _ => Reply::bytes(502, b"<html>bad gateway</html>"),
    })
    .await;
    let ingress = RelayIngress::with_timings(Account::new(&signal.url), timings());
    let gateway = ingress.telegram();
    let folder = tempfile::tempdir().unwrap();
    let destination = folder.path().join("in.bin");
    // No socket yet: no relay address.
    assert!(matches!(
        gateway.download("tok/1", &destination, 1_000).await,
        Err(AdapterError::Telegram {
            error_code: 503,
            ..
        })
    ));
    let _hold = ingress.acquire(Platform::Telegram);
    let mut peer = signal.peer().await;
    peer.frame().await;
    peer.ready(&["telegram"]).await;
    online(&ingress).await;

    gateway
        .download("tok/1", &destination, 1_000)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&destination).unwrap(), b"file-bytes");
    let big = folder.path().join("big.bin");
    assert_eq!(
        gateway.download("big", &big, 5).await,
        Err(AdapterError::Telegram {
            error_code: 413,
            description: "file_too_large".into(),
            retry_after: None
        })
    );
    assert!(!big.exists());
    assert_eq!(
        gateway
            .download("gone", &folder.path().join("gone.bin"), 1_000)
            .await,
        Err(AdapterError::Telegram {
            error_code: 404,
            description: "file_unavailable".into(),
            retry_after: None
        })
    );

    let upload = folder.path().join("out.txt");
    std::fs::write(&upload, b"report").unwrap();
    assert_eq!(gateway.upload("up", &upload).await, Ok(77));
    let request = signal
        .requests()
        .into_iter()
        .find(|r| r.path == "/v1/telegram/uploads/up")
        .unwrap();
    assert_eq!(
        request.header("content-type"),
        Some("application/octet-stream")
    );
    assert_eq!(request.body, b"report");
    assert_eq!(
        gateway.upload("refused", &upload).await,
        Err(AdapterError::Telegram {
            error_code: 400,
            description: "Bad Request: chat not found".into(),
            retry_after: Some(2)
        })
    );
    assert_eq!(
        gateway.upload("broken", &upload).await,
        Err(AdapterError::Telegram {
            error_code: 502,
            description: "upload_failed".into(),
            retry_after: None
        })
    );
    let empty = folder.path().join("empty.txt");
    std::fs::write(&empty, b"").unwrap();
    let before = signal.requests().len();
    assert_eq!(
        gateway.upload("up", &empty).await,
        Err(AdapterError::Telegram {
            error_code: 413,
            description: "file_too_large".into(),
            retry_after: None
        })
    );
    assert_eq!(signal.requests().len(), before);
}

/// A local HTTP proxy that opens CONNECT tunnels and logs the request lines.
async fn proxy() -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = Arc::clone(&lines);
    tokio::spawn(async move {
        loop {
            let Ok((mut client, _)) = listener.accept().await else {
                continue;
            };
            let log = Arc::clone(&log);
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if client.read(&mut byte).await.unwrap_or(0) == 0 {
                        return;
                    }
                    head.push(byte[0]);
                }
                let text = String::from_utf8_lossy(&head).to_string();
                let line = text.lines().next().unwrap_or_default().to_string();
                log.lock().unwrap().push(line.clone());
                let target = line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_string();
                let Ok(mut upstream) = TcpStream::connect(&target).await else {
                    let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
                    return;
                };
                if client
                    .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                    .await
                    .is_err()
                {
                    return;
                }
                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
            });
        }
    });
    (port, lines)
}

#[tokio::test]
async fn the_socket_goes_through_the_proxy_and_directly_after_a_failed_one() {
    let mut signal = Signal::plain().await;
    let account = Account::new(&signal.url);
    let (port, lines) = proxy().await;
    *account.proxy_rules.lock().unwrap() = format!("PROXY 127.0.0.1:{port}; DIRECT");
    let ingress = RelayIngress::with_timings(account.clone(), timings());
    let _hold = ingress.acquire(Platform::Slack);
    let mut peer = signal.peer().await;
    assert_eq!(peer.frame().await["token"], json!("ticket-1"));
    let target = signal
        .url
        .trim_start_matches("ws://")
        .split('/')
        .next()
        .unwrap()
        .to_string();
    assert_eq!(
        *lines.lock().unwrap(),
        vec![format!("CONNECT {target} HTTP/1.1")]
    );
    peer.ready(&[]).await;
    online(&ingress).await;
    drop(peer);

    // A proxy that does not answer: the next socket goes directly.
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead = closed.local_addr().unwrap().port();
    drop(closed);
    *account.proxy_rules.lock().unwrap() = format!("PROXY 127.0.0.1:{dead}");
    let mut direct = signal.peer().await;
    let hello = direct.frame().await;
    assert!(hello["token"] == json!("ticket-3") || hello["token"] == json!("ticket-2"));
    let proxied = account
        .log()
        .iter()
        .filter(|entry| entry.starts_with("proxy "))
        .count();
    // Three opens: through the proxy, the failed proxy, then directly without asking for the proxy.
    assert_eq!(account.tickets.load(Ordering::SeqCst), 3);
    assert_eq!(proxied, 2);
    assert_eq!(lines.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn changes_and_snapshots_follow_the_socket() {
    let mut signal = Signal::plain().await;
    let account = Account::new(&signal.url);
    *account.slack_ids.lock().unwrap() = Some(vec!["T2".into(), "T1".into()]);
    let ingress = RelayIngress::with_timings(account.clone(), timings());
    let changes: Arc<Mutex<Vec<IngressChange>>> = Arc::default();
    let log = Arc::clone(&changes);
    let _changes = ingress.on_change(Arc::new(move |change| log.lock().unwrap().push(change)));
    let _slack = ingress.acquire(Platform::Slack);
    let _telegram = ingress.acquire(Platform::Telegram);
    let mut peer = signal.peer().await;
    let hello = peer.frame().await;
    assert_eq!(hello["telegramRoute"], json!("telegram-ticket"));
    peer.ready(&["telegram"]).await;
    online(&ingress).await;
    let snapshot = ingress.snapshot();
    assert_eq!(snapshot.state, IngressState::Online);
    assert!(snapshot.telegram);
    assert_eq!(
        snapshot.slack_routes,
        Some(vec!["T1".to_string(), "T2".to_string()])
    );
    assert_eq!(snapshot.telegram_routes, Some(vec!["-100".to_string()]));
    assert_eq!(snapshot.discord_routes, None);
    let seen = changes.lock().unwrap().clone();
    assert!(seen.contains(&IngressChange::Ready));
    assert_eq!(seen.last(), Some(&IngressChange::State));
    assert_eq!(
        serde_json::to_value(&snapshot).unwrap(),
        json!({"state": "online", "telegram": true, "slackRoutes": ["T1", "T2"], "telegramRoutes": ["-100"], "discordRoutes": null, "webhookReady": false, "githubReady": false})
    );
}

#[tokio::test]
async fn holds_taken_together_open_one_socket() {
    let mut signal = Signal::plain().await;
    let ingress = RelayIngress::with_timings(Account::new(&signal.url), timings());
    let _slack = ingress.acquire(Platform::Slack);
    // A new platform before the first open ran: that open stops before it asks for a ticket, and the one socket has
    // both route tickets. No socket stays open that the ingress does not know.
    let _discord = ingress.acquire(Platform::Discord);
    let mut peer = signal.peer().await;
    let hello = peer.frame().await;
    assert_eq!(hello["token"], json!("ticket-1"));
    assert_eq!(hello["slackRoute"], json!("slack-ticket"));
    assert_eq!(hello["discordRoute"], json!("discord-ticket"));
    peer.ready(&[]).await;
    online(&ingress).await;
    assert!(signal.quiet(Duration::from_millis(300)).await);
    assert!(peer.silent(Duration::from_millis(10)).await);
}

#[tokio::test]
async fn dispose_closes_for_good() {
    let mut signal = Signal::plain().await;
    let ingress = RelayIngress::with_timings(Account::new(&signal.url), timings());
    let _hold = ingress.acquire(Platform::Slack);
    let mut peer = signal.peer().await;
    peer.frame().await;
    peer.ready(&[]).await;
    online(&ingress).await;
    ingress.dispose();
    assert_eq!(peer.end().await, Some(1000));
    assert_eq!(ingress.state(), IngressState::Unavailable);
    let _again = ingress.acquire(Platform::Discord);
    assert!(signal.quiet(Duration::from_millis(300)).await);
}
