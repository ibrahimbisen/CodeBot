//! `codebot://` and https deep links: port of `src/main/deep-link-router.ts` (the parsers of
//! `packages/contracts/src/{invite,plugin,agent-template,marketplace}-links.ts`) and the link flow of
//! `src/main/index.ts` (`acceptDeepLink`, `sendDeepLink`, `takePendingDeepLink`, `takeRendererDeepLink`).
//!
//! The parsers follow the WHATWG URL rules that Node's `URL` uses (the `url` crate implements the same standard): a
//! `codebot:` host keeps its case (an opaque host), `?` and `#` alone count as an empty search and hash, and the default
//! port of `https` is no port.
//!
//! Flow, as in Electron: a link of the renderer kinds (invite, plugin, agent template, Marketplace listing) waits in
//! one slot (the newest link wins). When the main window's page has asked for a link once (any `take-pending` channel,
//! "the receiver is ready") and is not loading, the link goes at once to the main window as its event, and the window
//! is shown. A page load or a renderer crash makes the receiver not ready again. MCP sign-in codes and Slack or
//! Discord install grants go to their services, never to the renderer.
use std::path::Path;

use serde_json::{Value, json};
use url::Url;

/// `CODEBOT_INVITE_ORIGIN` (also the plugin, agent template and Marketplace origin).
pub const CODEBOT_ORIGIN: &str = "https://codebot.example";
/// `CODEBOT_CONTROL_PLANE_ORIGIN`.
pub const CONTROL_PLANE_ORIGIN: &str = "https://api.codebot.example";
const INVITE_PATH: &str = "/join";
const INVITE_FIELDS: [&str; 4] = ["api", "fingerprint", "invite", "server"];
const PLUGIN_PATH_PREFIX: &str = "/plugins/";
const AGENT_TEMPLATE_PATH_PREFIX: &str = "/agents/";
const MARKETPLACE_PATH_PREFIX: &str = "/marketplace/";

pub const INVITE_INVALID: &str = "The CodeBot invitation link is invalid.";
pub const INVITE_UNPARSABLE: &str = "Enter a valid CodeBot invitation link.";
pub const PLUGIN_INVALID: &str = "The CodeBot plugin link is invalid.";
pub const AGENT_TEMPLATE_INVALID: &str = "The CodeBot agent link is invalid.";
pub const MARKETPLACE_INVALID: &str = "The CodeBot Marketplace link is invalid.";

/// The renderer channels of the links (`packages/contracts/src/ipc-endpoints.ts`).
pub const TAKE_PENDING_INVITE: &str = "servers:take-pending-invite";
pub const TAKE_PENDING_PLUGIN: &str = "plugins:take-pending-listing";
pub const TAKE_PENDING_MARKETPLACE: &str = "marketplace:take-pending-listing";
pub const TAKE_PENDING_AGENT_TEMPLATE: &str = "agent-templates:take-pending-link";
pub const CHANNELS: &[&str] =
    &[TAKE_PENDING_INVITE, TAKE_PENDING_PLUGIN, TAKE_PENDING_MARKETPLACE, TAKE_PENDING_AGENT_TEMPLATE];
pub const INVITE_EVENT: &str = "servers:invite";
pub const PLUGIN_EVENT: &str = "plugins:open-listing";
pub const MARKETPLACE_EVENT: &str = "marketplace:open-listing";
pub const AGENT_TEMPLATE_EVENT: &str = "agent-templates:open-link";

/// `InviteLinkOptions`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InviteOptions {
    pub allow_local_development_api_url: bool,
    pub self_hosted_api_origin: Option<String>,
}

impl InviteOptions {
    /// `inviteLinkOptions` of `src/main/index.ts`: a development build accepts `http://localhost:<port>` while
    /// `CODEBOT_DEV_REMOTE_ROLE` is `host` or `client`; `CODEBOT_AUTH_API_URL` can name a self-hosted account service.
    pub fn from_environment(packaged: bool, remote_role: Option<&str>, auth_api_url: Option<&str>) -> Self {
        Self {
            allow_local_development_api_url: !packaged && matches!(remote_role, Some("host" | "client")),
            self_hosted_api_origin: self_hosted_api_origin(auth_api_url),
        }
    }

    pub fn of_app(packaged: bool, remote_role: Option<&str>, user_data: &Path, auth_api_url: Option<&str>) -> Self {
        let service = codebot_account::settings::SettingsStore::in_folder(user_data, auth_api_url).url().ok().flatten();
        Self::from_environment(packaged, remote_role, service.as_deref())
    }
}

/// `InviteLinkPayload`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvitePayload {
    pub api_url: String,
    pub server_id: String,
    pub fingerprint: String,
    pub token: String,
}

/// `MarketplaceListingLink`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListingKind {
    Agent,
    Skill,
}

impl ListingKind {
    fn name(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Skill => "skill",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListingLink {
    pub kind: ListingKind,
    pub id: String,
}

impl ListingLink {
    pub fn to_json(&self) -> Value {
        json!({ "kind": self.kind.name(), "id": self.id })
    }
}

/// `DeepLink` of `src/main/deep-link-router.ts`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeepLink {
    Invite { url: String },
    Plugin { slug: String },
    AgentTemplate { id: String },
    Marketplace { link: ListingLink },
    McpAuth { state: String, code: String },
    SlackWorkspace { nonce: String, grant: String },
    DiscordGuild { nonce: String, grant: String },
}

impl DeepLink {
    /// The links that the renderer gets (`RendererDeepLink`).
    pub fn for_renderer(&self) -> bool {
        matches!(self, Self::Invite { .. } | Self::Plugin { .. } | Self::AgentTemplate { .. } | Self::Marketplace { .. })
    }

    /// The renderer event and its payload (`sendDeepLink`).
    pub fn renderer_event(&self) -> Option<(&'static str, Value)> {
        match self {
            Self::Invite { url } => Some((INVITE_EVENT, json!(url))),
            Self::Plugin { slug } => Some((PLUGIN_EVENT, json!(slug))),
            Self::AgentTemplate { id } => Some((AGENT_TEMPLATE_EVENT, json!(id))),
            Self::Marketplace { link } => Some((MARKETPLACE_EVENT, link.to_json())),
            _ => None,
        }
    }

    /// The payload of the `take-pending` channel of this link's kind, if `channel` is that channel.
    fn taken_by(&self, channel: &str) -> Option<Value> {
        match (self, channel) {
            (Self::Invite { url }, TAKE_PENDING_INVITE) => Some(json!(url)),
            (Self::Plugin { slug }, TAKE_PENDING_PLUGIN) => Some(json!(slug)),
            (Self::AgentTemplate { id }, TAKE_PENDING_AGENT_TEMPLATE) => Some(json!(id)),
            (Self::Marketplace { link }, TAKE_PENDING_MARKETPLACE) => Some(link.to_json()),
            _ => None,
        }
    }
}

/// Node's `url.search`, `url.hash`: `?` or `#` alone is empty.
fn has_text(part: Option<&str>) -> bool {
    part.is_some_and(|text| !text.is_empty())
}

/// The checks every link parser shares: no user, password, port, search and hash.
fn plain(url: &Url) -> bool {
    url.username().is_empty() && url.password().is_none() && url.port().is_none() && !has_text(url.query()) && !has_text(url.fragment())
}

fn host(url: &Url) -> &str {
    url.host_str().unwrap_or("")
}

fn origin(url: &Url) -> String {
    url.origin().ascii_serialization()
}

fn domain_label(value: &str, lowercase_only: bool) -> bool {
    let allowed = |c: char| c.is_ascii_digit() || if lowercase_only { c.is_ascii_lowercase() } else { c.is_ascii_alphanumeric() };
    let (Some(first), Some(last)) = (value.chars().next(), value.chars().last()) else { return false };
    allowed(first) && allowed(last) && value.chars().all(|c| allowed(c) || c == '-')
}

/// `TRY_CLOUDFLARE_HOST_PATTERN`: `^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\.trycloudflare\.com$`.
fn try_cloudflare_host(hostname: &str) -> bool {
    hostname.strip_suffix(".trycloudflare.com").is_some_and(|label| domain_label(label, true))
}

/// `isCodeBotTeamApiHostname` (`packages/contracts/src/validation.ts`): `<slug>-<8 base32 letters>-host.codebot.example`,
/// not `vnc-…`, the slug 6 to 44 characters without `--`.
pub fn team_api_hostname(hostname: &str) -> bool {
    let Some(rest) = hostname.strip_suffix("-host.codebot.example") else { return false };
    let Some(split) = rest.len().checked_sub(9) else { return false };
    let (slug, tail) = rest.split_at_checked(split).unwrap_or(("", ""));
    let Some(code) = tail.strip_prefix('-') else { return false };
    let base32 = code.len() == 8 && code.chars().all(|c| c.is_ascii_lowercase() || ('2'..='7').contains(&c));
    base32
        && domain_label(slug, true)
        && !hostname.starts_with("vnc-")
        && (6..=44).contains(&slug.len())
        && !slug.contains("--")
}

fn uuid(value: &str) -> bool {
    let groups: Vec<&str> = value.split('-').collect();
    let hex = |text: &str| text.chars().all(|c| c.is_ascii_hexdigit());
    groups.len() == 5
        && [8, 4, 4, 4, 12].iter().zip(&groups).all(|(length, group)| group.len() == *length && hex(group))
        && groups[2].starts_with('4')
        && groups[3].starts_with(['8', '9', 'a', 'b', 'A', 'B'])
}

/// `BASE64URL_SECRET_PATTERN`: `^[A-Za-z0-9_-]{32,64}$`.
fn base64url_secret(value: &str) -> bool {
    (32..=64).contains(&value.len()) && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// `isValidRemoteApiUrl`.
pub fn valid_remote_api_url(value: &str, options: &InviteOptions) -> bool {
    let Ok(url) = Url::parse(value) else { return false };
    let local_development = options.allow_local_development_api_url
        && url.scheme() == "http"
        && host(&url) == "localhost"
        && url.port().is_some();
    url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && !has_text(url.query())
        && !has_text(url.fragment())
        && (local_development
            || self_hosted(&url, options)
            || (url.scheme() == "https"
                && url.port().is_none()
                && (origin(&url) == CONTROL_PLANE_ORIGIN || try_cloudflare_host(host(&url)) || team_api_hostname(host(&url)))))
}

fn self_hosted(url: &Url, options: &InviteOptions) -> bool {
    url.scheme() == "https" && options.self_hosted_api_origin.as_deref() == Some(origin(url).as_str())
}

/// `selfHostedApiOrigin`: an https account service that is not CodeBot's own.
pub fn self_hosted_api_origin(api_url: Option<&str>) -> Option<String> {
    let url = Url::parse(api_url.filter(|text| !text.is_empty())?).ok()?;
    let origin = origin(&url);
    (url.scheme() == "https"
        && origin != CODEBOT_ORIGIN
        && !valid_remote_api_url(&format!("{origin}/"), &InviteOptions::default()))
    .then_some(origin)
}

/// `parseInviteUrl`.
pub fn parse_invite_url(value: &str, options: &InviteOptions) -> Result<InvitePayload, &'static str> {
    let url = Url::parse(value).map_err(|_| INVITE_UNPARSABLE)?;
    let canonical = url.scheme() == "https" && origin(&url) == CODEBOT_ORIGIN && url.path() == INVITE_PATH;
    let custom = url.scheme() == "codebot" && host(&url) == "join" && matches!(url.path(), "" | "/");
    let fields_only = {
        let mut keys: Vec<String> = url.query_pairs().map(|(key, _)| key.into_owned()).collect();
        keys.sort();
        keys == INVITE_FIELDS
    };
    if !(canonical || custom)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || has_text(url.fragment())
        || !fields_only
    {
        return Err(INVITE_INVALID);
    }
    let field = |name: &str| url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.into_owned()).unwrap_or_default();
    let payload = InvitePayload {
        api_url: field("api"),
        server_id: field("server"),
        fingerprint: field("fingerprint"),
        token: field("invite"),
    };
    if !valid_remote_api_url(&payload.api_url, options)
        || !uuid(&payload.server_id)
        || !base64url_secret(&payload.fingerprint)
        || !base64url_secret(&payload.token)
    {
        return Err(INVITE_INVALID);
    }
    Ok(payload)
}

/// The path after the canonical prefix or after the `codebot://<host>` host, or `None` when the link is neither.
fn link_rest(url: &Url, prefix: &str, custom_host: &str) -> Option<String> {
    let canonical = url.scheme() == "https" && origin(url) == CODEBOT_ORIGIN && url.path().starts_with(prefix);
    let custom = url.scheme() == "codebot" && host(url) == custom_host;
    if !(canonical || custom) || !plain(url) {
        return None;
    }
    Some(if canonical { url.path()[prefix.len()..].to_owned() } else { url.path().strip_prefix('/').unwrap_or(url.path()).to_owned() })
}

/// `PLUGIN_SLUG_PATTERN` and `MARKETPLACE_SKILL_SLUG_PATTERN` (`max` characters after the first),
/// `MARKETPLACE_AGENT_ID_PATTERN`.
fn slug(value: &str, max_rest: usize) -> bool {
    let mut chars = value.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && value.len() <= max_rest + 1
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// `parsePluginUrl`.
pub fn parse_plugin_url(value: &str) -> Result<String, &'static str> {
    let url = Url::parse(value).map_err(|_| PLUGIN_INVALID)?;
    let rest = link_rest(&url, PLUGIN_PATH_PREFIX, "plugins").ok_or(PLUGIN_INVALID)?;
    (!rest.contains('/') && slug(&rest, 62)).then_some(rest).ok_or(PLUGIN_INVALID)
}

/// `parseAgentTemplateUrl`: the id is 22 characters of `[A-Za-z0-9_-]`.
pub fn parse_agent_template_url(value: &str) -> Result<String, &'static str> {
    let url = Url::parse(value).map_err(|_| AGENT_TEMPLATE_INVALID)?;
    let rest = link_rest(&url, AGENT_TEMPLATE_PATH_PREFIX, "agents").ok_or(AGENT_TEMPLATE_INVALID)?;
    let id = !rest.contains('/') && rest.len() == 22 && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    id.then_some(rest).ok_or(AGENT_TEMPLATE_INVALID)
}

/// `parseMarketplaceUrl`: `agents/<id>` or `skills/<slug>`.
pub fn parse_marketplace_url(value: &str) -> Result<ListingLink, &'static str> {
    let url = Url::parse(value).map_err(|_| MARKETPLACE_INVALID)?;
    let rest = link_rest(&url, MARKETPLACE_PATH_PREFIX, "marketplace").ok_or(MARKETPLACE_INVALID)?;
    let mut parts = rest.split('/');
    let (segment, id, extra) = (parts.next(), parts.next(), parts.next());
    let kind = match segment {
        Some("agents") => ListingKind::Agent,
        Some("skills") => ListingKind::Skill,
        _ => return Err(MARKETPLACE_INVALID),
    };
    let (Some(id), None) = (id, extra) else { return Err(MARKETPLACE_INVALID) };
    let valid = match kind {
        ListingKind::Agent => slug(id, 127),
        ListingKind::Skill => slug(id, 63),
    };
    valid.then(|| ListingLink { kind, id: id.to_owned() }).ok_or(MARKETPLACE_INVALID)
}

/// `URLSearchParams.get`: the first value, `None` when it is missing or empty (the TypeScript checks are truthy).
fn search_value(url: &Url, name: &str) -> Option<String> {
    url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.into_owned()).filter(|value| !value.is_empty())
}

/// `parseMcpAuthUrl` and `parseSlackUrl`.
fn parse_codebot_callback(value: &str) -> Option<DeepLink> {
    let url = Url::parse(value).ok()?;
    if url.scheme() != "codebot" {
        return None;
    }
    match host(&url) {
        "mcp-auth" => Some(DeepLink::McpAuth { code: search_value(&url, "code")?, state: search_value(&url, "state")? }),
        "slack-workspace" => {
            Some(DeepLink::SlackWorkspace { nonce: search_value(&url, "nonce")?, grant: search_value(&url, "grant")? })
        }
        "discord-guild" => {
            Some(DeepLink::DiscordGuild { nonce: search_value(&url, "nonce")?, grant: search_value(&url, "grant")? })
        }
        _ => None,
    }
}

/// `parseDeepLink`: invite, plugin, agent template, Marketplace, MCP sign-in, then the Slack and Discord installs.
pub fn parse_deep_link(value: &str, options: &InviteOptions) -> Option<DeepLink> {
    if parse_invite_url(value, options).is_ok() {
        return Some(DeepLink::Invite { url: value.to_owned() });
    }
    if let Ok(slug) = parse_plugin_url(value) {
        return Some(DeepLink::Plugin { slug });
    }
    if let Ok(id) = parse_agent_template_url(value) {
        return Some(DeepLink::AgentTemplate { id });
    }
    if let Ok(link) = parse_marketplace_url(value) {
        return Some(DeepLink::Marketplace { link });
    }
    parse_codebot_callback(value)
}

/// `findDeepLink`: the first argument that is a link.
pub fn find_deep_link<S: AsRef<str>>(values: &[S], options: &InviteOptions) -> Option<DeepLink> {
    values.iter().find_map(|value| parse_deep_link(value.as_ref(), options))
}

/// What the shell does with an accepted link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Accepted {
    /// Kept for the renderer; nothing to send yet (no ready receiver).
    Kept,
    /// Show the main window and send this event to it; call [`Router::sent`] when the send worked.
    Send { channel: &'static str, payload: Value },
    /// An MCP sign-in code (`receiveMcpAuthorizationCode`).
    McpAuth { state: String, code: String },
    /// A Slack or Discord install grant (`receiveMessagingInstall`).
    MessagingInstall { platform: &'static str, nonce: String, grant: String },
}

/// The link slot of the main window (`pendingDeepLink` and `deepLinkReceiverReady`).
#[derive(Debug, Default)]
pub struct Router {
    pending: Option<DeepLink>,
    receiver_ready: bool,
}

impl Router {
    /// The start: the first renderer link of the launch arguments (`takeRendererDeepLink(findDeepLink(argv))`).
    pub fn with_launch_arguments<S: AsRef<str>>(arguments: &[S], options: &InviteOptions) -> Self {
        Self { pending: find_deep_link(arguments, options).filter(DeepLink::for_renderer), receiver_ready: false }
    }

    /// `acceptDeepLink`. `main_window_ready` is true while a main window exists and its page is not loading.
    pub fn accept(&mut self, link: DeepLink, main_window_ready: bool) -> Accepted {
        match link {
            DeepLink::McpAuth { state, code } => Accepted::McpAuth { state, code },
            DeepLink::SlackWorkspace { nonce, grant } => Accepted::MessagingInstall { platform: "slack", nonce, grant },
            DeepLink::DiscordGuild { nonce, grant } => Accepted::MessagingInstall { platform: "discord", nonce, grant },
            link => {
                let event = link.renderer_event();
                self.pending = Some(link);
                match event {
                    Some((channel, payload)) if main_window_ready && self.receiver_ready => Accepted::Send { channel, payload },
                    _ => Accepted::Kept,
                }
            }
        }
    }

    /// The send of [`Accepted::Send`] reached the page: the slot is empty again.
    pub fn sent(&mut self) {
        self.pending = None;
    }

    /// `takePendingDeepLink(kind)` for the channel of that kind: the receiver is ready from now on.
    pub fn take(&mut self, channel: &str) -> Value {
        self.receiver_ready = true;
        match self.pending.as_ref().and_then(|link| link.taken_by(channel)) {
            Some(payload) => {
                self.pending = None;
                payload
            }
            None => Value::Null,
        }
    }

    pub fn receiver_ready(&self) -> bool {
        self.receiver_ready
    }

    /// The main page starts to load, or its renderer stopped (`onRendererLoadStarted`, `onRendererGone`).
    pub fn renderer_reset(&mut self) {
        self.receiver_ready = false;
    }

    #[cfg(test)]
    fn pending(&self) -> Option<&DeepLink> {
        self.pending.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: &str = "4f8d2c1a-9b7e-4c3d-8a2b-1c0d9e8f7a6b";
    const FINGERPRINT: &str = "abcdefghijklmnopqrstuvwxyzABCDEF012345";
    const TOKEN: &str = "ZYXWVUTSRQPONMLKJIHGFEDCBA_-9876543210";

    fn invite(origin_and_path: &str, api: &str) -> String {
        format!("{origin_and_path}?api={api}&server={SERVER}&fingerprint={FINGERPRINT}&invite={TOKEN}")
    }

    fn options() -> InviteOptions {
        InviteOptions::default()
    }

    #[test]
    fn invitation_links_match_the_contract_rules() {
        let api = "https%3A%2F%2Fapi.codebot.example%2F";
        let payload = parse_invite_url(&invite("https://codebot.example/join", api), &options()).unwrap();
        assert_eq!(payload.api_url, "https://api.codebot.example/");
        assert_eq!(payload.server_id, SERVER);
        assert_eq!(payload.token, TOKEN);
        for accepted in [
            invite("codebot://join", api),
            invite("codebot://join/", api),
            invite("https://CODEBOT.example:443/join", api),
            format!("{}#", invite("https://codebot.example/join", api)),
            invite("https://codebot.example/join", "https://my-team1-abcdefgh-host.codebot.example/"),
            invite("https://codebot.example/join", "https://quiet-cat-1.trycloudflare.com/"),
        ] {
            assert!(parse_invite_url(&accepted, &options()).is_ok(), "{accepted}");
        }
        for refused in [
            invite("codebot://JOIN", api),
            invite("codebot://join/x", api),
            invite("codebot:join", api),
            invite("https://codebot.example/join/", api),
            invite("http://codebot.example/join", api),
            invite("https://user@codebot.example/join", api),
            invite("codebot://join:80", api),
            format!("{}#x", invite("https://codebot.example/join", api)),
            format!("{}&extra=1", invite("https://codebot.example/join", api)),
            format!("{}&api=2", invite("https://codebot.example/join", api)),
            invite("https://codebot.example/join", "https%3A%2F%2Fevil.example%2F"),
            invite("https://codebot.example/join", "https%3A%2F%2Fapi.codebot.example%2Fx"),
            invite("https://codebot.example/join", "https%3A%2F%2Fapi.codebot.example%3A8443%2F"),
            invite("https://codebot.example/join", "http%3A%2F%2Flocalhost%3A8787%2F"),
            invite("https://codebot.example/join", "https://vnc-abcdef-abcdefgh-host.codebot.example/"),
            invite("https://codebot.example/join", "https://my--team-abcdefgh-host.codebot.example/"),
            invite("https://codebot.example/join", "https://short-abcdefgh-host.codebot.example/"),
            invite("https://codebot.example/join", "https://my-team1-abcdefg1-host.codebot.example/"),
        ] {
            assert_eq!(parse_invite_url(&refused, &options()), Err(INVITE_INVALID), "{refused}");
        }
        assert_eq!(parse_invite_url("not a link", &options()), Err(INVITE_UNPARSABLE));
        let short_token = invite("codebot://join", api).replace(TOKEN, "short");
        assert_eq!(parse_invite_url(&short_token, &options()), Err(INVITE_INVALID));
        let not_v4 = invite("codebot://join", api).replace("-4c3d-", "-5c3d-");
        assert_eq!(parse_invite_url(&not_v4, &options()), Err(INVITE_INVALID));
        let upper = invite("codebot://join", api).replace(SERVER, &SERVER.to_uppercase());
        assert!(parse_invite_url(&upper, &options()).is_ok(), "the UUID pattern ignores case");
    }

    #[test]
    fn development_and_self_hosted_api_urls() {
        let local = invite("codebot://join", "http%3A%2F%2Flocalhost%3A8787%2F");
        let development = InviteOptions::from_environment(false, Some("client"), None);
        assert!(parse_invite_url(&local, &development).is_ok());
        assert!(parse_invite_url(&local, &InviteOptions::from_environment(true, Some("client"), None)).is_err());
        assert!(parse_invite_url(&local, &InviteOptions::from_environment(false, Some("other"), None)).is_err());
        let no_port = invite("codebot://join", "http%3A%2F%2Flocalhost%2F");
        assert!(parse_invite_url(&no_port, &development).is_err());

        assert_eq!(self_hosted_api_origin(Some("https://teams.example.org/v1")), Some("https://teams.example.org".into()));
        assert_eq!(self_hosted_api_origin(Some("https://codebot.example/")), None);
        assert_eq!(self_hosted_api_origin(Some("https://api.codebot.example")), None);
        assert_eq!(self_hosted_api_origin(Some("http://teams.example.org")), None);
        assert_eq!(self_hosted_api_origin(Some("")), None);
        assert_eq!(self_hosted_api_origin(None), None);
        let own = InviteOptions::from_environment(true, None, Some("https://teams.example.org"));
        let link = invite("codebot://join", "https%3A%2F%2Fteams.example.org%2F");
        assert!(parse_invite_url(&link, &own).is_ok());
        assert!(parse_invite_url(&link, &options()).is_err());
    }

    #[test]
    fn a_link_of_the_account_service_of_the_app_is_taken() {
        let folder = tempfile::tempdir().unwrap();
        let link = |service: &str| invite("codebot://join", &format!("{}%2F", service.replace(':', "%3A").replace('/', "%2F")));
        let built_in = link(codebot_account::settings::DEFAULT_URL);
        let app = InviteOptions::of_app(true, None, folder.path(), None);
        assert_eq!(parse_deep_link(&built_in, &app), Some(DeepLink::Invite { url: built_in.clone() }));
        assert_eq!(parse_deep_link(&link("https://evil.example"), &app), None);

        let store = codebot_account::settings::SettingsStore::in_folder(folder.path(), None);
        store.write(Some("https://teams.example.org")).unwrap();
        let saved = InviteOptions::of_app(true, None, folder.path(), None);
        assert!(parse_deep_link(&link("https://teams.example.org"), &saved).is_some());
        assert_eq!(parse_deep_link(&built_in, &saved), None);
        let fixed = InviteOptions::of_app(true, None, folder.path(), Some("https://other.example.org"));
        assert!(parse_deep_link(&link("https://other.example.org"), &fixed).is_some());
        assert_eq!(parse_deep_link(&link("https://teams.example.org"), &fixed), None);
    }

    #[test]
    fn plugin_agent_and_marketplace_links() {
        assert_eq!(parse_plugin_url("https://codebot.example/plugins/my-plugin").unwrap(), "my-plugin");
        assert_eq!(parse_plugin_url("codebot://plugins/my-plugin").unwrap(), "my-plugin");
        assert_eq!(parse_plugin_url("codebot://plugins/my-plugin?"), Ok("my-plugin".into()));
        for refused in [
            "codebot://plugins",
            "codebot://plugins/",
            "codebot://plugins/a/b",
            "codebot://plugins/My-plugin",
            "codebot://plugins/-plugin",
            "codebot://plugins/p?x=1",
            "codebot://plugins/p#x",
            "https://codebot.example/plugins/",
            "https://codebot.example/plugins/a/",
            "https://other.example/plugins/a",
        ] {
            assert_eq!(parse_plugin_url(refused), Err(PLUGIN_INVALID), "{refused}");
        }
        assert!(parse_plugin_url(&format!("codebot://plugins/a{}", "b".repeat(62))).is_ok());
        assert!(parse_plugin_url(&format!("codebot://plugins/a{}", "b".repeat(63))).is_err());

        let id = "AbCdEfGhIjKlMnOpQrSt_-";
        assert_eq!(parse_agent_template_url(&format!("https://codebot.example/agents/{id}")).unwrap(), id);
        assert_eq!(parse_agent_template_url(&format!("codebot://agents/{id}")).unwrap(), id);
        assert!(parse_agent_template_url(&format!("codebot://agents/{id}x")).is_err());
        assert!(parse_agent_template_url("codebot://agents/short").is_err());

        let agent = parse_marketplace_url("codebot://marketplace/agents/research-bot").unwrap();
        assert_eq!(agent.to_json(), json!({ "kind": "agent", "id": "research-bot" }));
        let skill = parse_marketplace_url("https://codebot.example/marketplace/skills/pdf").unwrap();
        assert_eq!(skill.to_json(), json!({ "kind": "skill", "id": "pdf" }));
        for refused in [
            "codebot://marketplace/agents",
            "codebot://marketplace/agents/a/b",
            "codebot://marketplace/tools/a",
            "https://codebot.example/marketplace",
            "https://codebot.example/marketplace/agents/",
        ] {
            assert_eq!(parse_marketplace_url(refused), Err(MARKETPLACE_INVALID), "{refused}");
        }
        assert!(parse_marketplace_url(&format!("codebot://marketplace/skills/a{}", "b".repeat(64))).is_err());
        assert!(parse_marketplace_url(&format!("codebot://marketplace/agents/a{}", "b".repeat(64))).is_ok());
    }

    #[test]
    fn callbacks_need_both_values() {
        let options = options();
        assert_eq!(
            parse_deep_link("codebot://mcp-auth?code=c1&state=s1", &options),
            Some(DeepLink::McpAuth { state: "s1".into(), code: "c1".into() })
        );
        assert_eq!(parse_deep_link("codebot://mcp-auth?code=c1", &options), None);
        assert_eq!(parse_deep_link("codebot://mcp-auth?code=&state=s", &options), None);
        assert_eq!(
            parse_deep_link("codebot://slack-workspace?nonce=n&grant=g", &options),
            Some(DeepLink::SlackWorkspace { nonce: "n".into(), grant: "g".into() })
        );
        assert_eq!(
            parse_deep_link("codebot://discord-guild?nonce=n&grant=g+h", &options),
            Some(DeepLink::DiscordGuild { nonce: "n".into(), grant: "g h".into() })
        );
        assert_eq!(parse_deep_link("codebot://other?nonce=n&grant=g", &options), None);
        assert_eq!(parse_deep_link("https://example.com/", &options), None);
        assert_eq!(
            find_deep_link(&["--flag", "/path/to/app", "codebot://plugins/a", "codebot://plugins/b"], &options),
            Some(DeepLink::Plugin { slug: "a".into() })
        );
    }

    #[test]
    fn the_router_keeps_one_link_until_the_main_page_takes_it() {
        let options = options();
        let arguments = ["app", "codebot://mcp-auth?code=c&state=s", "codebot://plugins/first"];
        let mut router = Router::with_launch_arguments(&arguments, &options);
        assert_eq!(router.pending(), None, "the first link of the arguments is not a renderer link");
        let mut router_two = Router::with_launch_arguments(&["app", "codebot://plugins/first"], &options);
        assert_eq!(router_two.take(TAKE_PENDING_INVITE), Value::Null, "another kind stays");
        assert_eq!(router_two.take(TAKE_PENDING_PLUGIN), json!("first"));
        assert_eq!(router_two.take(TAKE_PENDING_PLUGIN), Value::Null);

        let link = parse_deep_link("codebot://marketplace/skills/pdf", &options).unwrap();
        assert_eq!(router.accept(link.clone(), true), Accepted::Kept, "no page asked yet");
        assert_eq!(router.take(TAKE_PENDING_MARKETPLACE), json!({ "kind": "skill", "id": "pdf" }));
        let next = parse_deep_link("codebot://agents/AbCdEfGhIjKlMnOpQrSt_-", &options).unwrap();
        assert_eq!(
            router.accept(next.clone(), true),
            Accepted::Send { channel: AGENT_TEMPLATE_EVENT, payload: json!("AbCdEfGhIjKlMnOpQrSt_-") }
        );
        assert_eq!(router.pending(), Some(&next), "kept until the send worked");
        router.sent();
        assert_eq!(router.pending(), None);
        assert_eq!(router.accept(link.clone(), false), Accepted::Kept, "the page is loading");
        router.renderer_reset();
        assert_eq!(router.accept(next.clone(), true), Accepted::Kept, "a new page must ask again");
        assert_eq!(router.take(TAKE_PENDING_MARKETPLACE), Value::Null, "the newest link wins");
        assert_eq!(router.take(TAKE_PENDING_AGENT_TEMPLATE), json!("AbCdEfGhIjKlMnOpQrSt_-"));

        let callback = parse_deep_link("codebot://slack-workspace?nonce=n&grant=g", &options).unwrap();
        assert_eq!(
            router.accept(callback, true),
            Accepted::MessagingInstall { platform: "slack", nonce: "n".into(), grant: "g".into() }
        );
        let code = parse_deep_link("codebot://mcp-auth?code=c&state=s", &options).unwrap();
        assert_eq!(router.accept(code, true), Accepted::McpAuth { state: "s".into(), code: "c".into() });
        assert_eq!(router.pending(), None, "callbacks never wait for the renderer");
    }

    #[test]
    fn the_channels_are_app_channels_of_the_contracts() {
        let contract = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/contracts/src/ipc-endpoints.ts")).unwrap();
        let requests = codebot_core::domain_endpoints::contract_request_channels(&contract);
        let events = codebot_core::domain_endpoints::contract_event_channels(&contract);
        for channel in CHANNELS {
            assert!(requests.contains(*channel), "{channel}");
        }
        for event in [INVITE_EVENT, PLUGIN_EVENT, MARKETPLACE_EVENT, AGENT_TEMPLATE_EVENT] {
            assert!(events.contains(event), "{event}");
        }
    }

    #[test]
    fn the_texts_match_the_contracts() {
        let read = |file: &str| std::fs::read_to_string(format!("{}/../../packages/contracts/src/{file}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let invite = read("invite-links.ts");
        for text in [INVITE_INVALID, INVITE_UNPARSABLE, CODEBOT_ORIGIN, CONTROL_PLANE_ORIGIN] {
            assert!(invite.contains(&format!("\"{text}\"")), "{text}");
        }
        assert!(read("plugin-links.ts").contains(&format!("\"{PLUGIN_INVALID}\"")));
        assert!(read("agent-template-links.ts").contains(&format!("\"{AGENT_TEMPLATE_INVALID}\"")));
        assert!(read("marketplace-links.ts").contains(&format!("\"{MARKETPLACE_INVALID}\"")));
        let validation = read("validation.ts");
        assert!(validation.contains("const TEAM_HOST_SLUG_MIN_LENGTH = 6;"));
        assert!(validation.contains("const TEAM_HOST_SLUG_MAX_LENGTH = 44;"));
        assert!(validation.contains(r"-host\.codebot\.example$/u"));
    }
}
