//! `packages/contracts/src/invite-links.ts`: invitation links (`https://codebot.example/join?...` and
//! `codebot://join?...`) and the API addresses they may name.
use url::Url;

pub const INVITE_ORIGIN: &str = "https://codebot.example";
pub const INVITE_PATH: &str = "/join";
pub const CONTROL_PLANE_ORIGIN: &str = "https://api.codebot.example";
const INVITE_FIELDS: [&str; 4] = ["api", "fingerprint", "invite", "server"];
const WEB_INVITE_FIELDS: usize = 3;
const LINK_STARTS: [&str; 2] = ["codebot://join", "https://"];
const INVALID: &str = "The CodeBot invitation link is invalid.";

/// `InviteLinkPayload`.
#[derive(Debug, Clone, PartialEq)]
pub struct InvitePayload {
    pub api_url: String,
    pub server_id: String,
    pub fingerprint: String,
    pub token: String,
}

/// `InviteLinkOptions`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InviteOptions {
    pub allow_local_development_api_url: bool,
    pub self_hosted_api_origin: Option<String>,
}

fn origin(url: &Url) -> String {
    url.origin().ascii_serialization()
}

fn is_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            14 => *byte == b'4',
            19 => matches!(byte.to_ascii_lowercase(), b'8' | b'9' | b'a' | b'b'),
            _ => byte.is_ascii_hexdigit(),
        })
}

/// `BASE64URL_SECRET_PATTERN`: `^[A-Za-z0-9_-]{32,64}$`.
fn is_secret(value: &str) -> bool {
    (32..=64).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_domain_label(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        && bytes[0] != b'-'
        && bytes[bytes.len() - 1] != b'-'
}

/// `isCodeBotTeamApiHostname`: `<slug>-<8 base32>-host.codebot.example`, the slug 6 to 44 characters, no `--`.
pub fn is_team_api_hostname(value: &str) -> bool {
    let Some(stem) = value.strip_suffix("-host.codebot.example") else { return false };
    let Some((slug, code)) = stem.rsplit_once('-') else { return false };
    let lower_label = slug.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    code.len() == 8
        && code.bytes().all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
        && lower_label
        && is_domain_label(slug)
        && !value.starts_with("vnc-")
        && (6..=44).contains(&slug.len())
        && !slug.contains("--")
}

fn is_try_cloudflare(host: &str) -> bool {
    host.strip_suffix(".trycloudflare.com").is_some_and(|label| {
        label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') && is_domain_label(label)
    })
}

/// `isSelfHostedApiUrl(url, options)`.
fn is_self_hosted(url: &Url, options: &InviteOptions) -> bool {
    url.scheme() == "https" && options.self_hosted_api_origin.as_deref() == Some(origin(url).as_str())
}

fn empty_search(url: &Url) -> bool {
    url.query().is_none_or(str::is_empty)
}

fn empty_hash(url: &Url) -> bool {
    url.fragment().is_none_or(str::is_empty)
}

/// `isValidRemoteApiUrl(value, options)`.
pub fn is_valid_remote_api_url(value: &str, options: &InviteOptions) -> bool {
    let Ok(url) = Url::parse(value) else { return false };
    let host = url.host_str().unwrap_or_default();
    let local_development =
        options.allow_local_development_api_url && url.scheme() == "http" && host == "localhost" && url.port().is_some();
    url.username().is_empty()
        && url.password().is_none_or(str::is_empty)
        && url.path() == "/"
        && empty_search(&url)
        && empty_hash(&url)
        && (local_development
            || is_self_hosted(&url, options)
            || (url.scheme() == "https"
                && url.port().is_none()
                && (origin(&url) == CONTROL_PLANE_ORIGIN || is_try_cloudflare(host) || is_team_api_hostname(host))))
}

/// `selfHostedApiOrigin(apiUrl)`.
pub fn self_hosted_api_origin(api_url: Option<&str>) -> Option<String> {
    let url = Url::parse(api_url.filter(|value| !value.is_empty())?).ok()?;
    let origin = origin(&url);
    (url.scheme() == "https" && origin != INVITE_ORIGIN && !is_valid_remote_api_url(&format!("{origin}/"), &InviteOptions::default()))
        .then_some(origin)
}

fn validate(payload: &InvitePayload, options: &InviteOptions) -> Result<(), String> {
    if !is_valid_remote_api_url(&payload.api_url, options)
        || !is_uuid(&payload.server_id)
        || !is_secret(&payload.fingerprint)
        || !is_secret(&payload.token)
    {
        return Err(INVALID.into());
    }
    Ok(())
}

/// `parseInviteUrl(value, options)`.
pub fn parse_invite_url(value: &str, options: &InviteOptions) -> Result<InvitePayload, String> {
    let url = Url::parse(value).map_err(|_| "Enter a valid CodeBot invitation link.".to_string())?;
    let canonical = url.scheme() == "https" && origin(&url) == INVITE_ORIGIN && url.path() == INVITE_PATH;
    let custom = url.scheme() == "codebot" && url.host_str() == Some("join") && (url.path().is_empty() || url.path() == "/");
    let pairs: Vec<(String, String)> = url.query_pairs().map(|(key, value)| (key.into_owned(), value.into_owned())).collect();
    let mut keys: Vec<&str> = pairs.iter().map(|(key, _)| key.as_str()).collect();
    keys.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    if url.scheme() != "codebot" && url.path() == INVITE_PATH && empty_search(&url) && !empty_hash(&url) {
        return parse_web_invite(&url, options);
    }
    let only_fields = keys.len() == INVITE_FIELDS.len()
        && INVITE_FIELDS.iter().enumerate().all(|(index, field)| {
            keys[index] == *field && pairs.iter().filter(|(key, _)| key == field).count() == 1
        });
    if (!canonical && !custom)
        || !url.username().is_empty()
        || url.password().is_some_and(|password| !password.is_empty())
        || url.port().is_some()
        || !empty_hash(&url)
        || !only_fields
    {
        return Err(INVALID.into());
    }
    let field = |name: &str| pairs.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone()).unwrap_or_default();
    let payload =
        InvitePayload { api_url: field("api"), server_id: field("server"), fingerprint: field("fingerprint"), token: field("invite") };
    validate(&payload, options)?;
    Ok(payload)
}

fn is_link_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || ":/?#&=%._~-".contains(character)
}

fn links_in(text: &str) -> Vec<String> {
    let text = text.replace("&amp;", "&");
    let mut starts: Vec<usize> = LINK_STARTS.iter().flat_map(|start| text.match_indices(start).map(|(index, _)| index)).collect();
    starts.sort_unstable();
    starts
        .into_iter()
        .map(|start| {
            let rest = &text[start..];
            let end = rest.find(|character: char| !is_link_character(character)).unwrap_or(rest.len());
            rest[..end].trim_end_matches(['.', ':', '?', '~', '&', '#', '/', '%']).to_string()
        })
        .collect()
}

pub fn parse_pasted_invite(text: &str, options: &InviteOptions) -> Result<InvitePayload, String> {
    let exact = parse_invite_url(text.trim(), options);
    if exact.is_ok() {
        return exact;
    }
    let links = links_in(text);
    match links.iter().find_map(|link| parse_invite_url(link, options).ok()) {
        Some(payload) => Ok(payload),
        None if links.is_empty() => exact,
        None => Err(INVALID.into()),
    }
}

fn parse_web_invite(url: &Url, options: &InviteOptions) -> Result<InvitePayload, String> {
    let pairs: Vec<(String, String)> =
        url::form_urlencoded::parse(url.fragment().unwrap_or_default().as_bytes()).map(|(key, value)| (key.into_owned(), value.into_owned())).collect();
    let field = |name: &str| {
        let mut found = pairs.iter().filter(|(key, _)| key == name).map(|(_, value)| value.clone());
        found.next().filter(|_| found.next().is_none()).ok_or_else(|| INVALID.to_string())
    };
    if pairs.len() != WEB_INVITE_FIELDS || !url.username().is_empty() || url.password().is_some() {
        return Err(INVALID.into());
    }
    let payload = InvitePayload { api_url: format!("{}/", origin(url)), server_id: field("server")?, fingerprint: field("fingerprint")?, token: field("invite")? };
    validate(&payload, options)?;
    Ok(payload)
}

fn write_payload(mut url: Url, payload: &InvitePayload) -> String {
    url.query_pairs_mut()
        .append_pair("api", &payload.api_url)
        .append_pair("server", &payload.server_id)
        .append_pair("fingerprint", &payload.fingerprint)
        .append_pair("invite", &payload.token);
    url.to_string()
}

/// `createInviteUrl(payload, options)`.
pub fn create_invite_url(payload: &InvitePayload, options: &InviteOptions) -> Result<String, String> {
    validate(payload, options)?;
    let api = Url::parse(&payload.api_url).map_err(|_| INVALID.to_string())?;
    if is_self_hosted(&api, options) {
        return create_web_invite_url(payload, options);
    }
    Ok(write_payload(Url::parse("https://codebot.example/join").map_err(|_| INVALID.to_string())?, payload))
}

pub fn create_web_invite_url(payload: &InvitePayload, options: &InviteOptions) -> Result<String, String> {
    validate(payload, options)?;
    let mut url = Url::parse(&payload.api_url).map_err(|_| INVALID.to_string())?;
    url.set_path(INVITE_PATH);
    let secret = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("server", &payload.server_id)
        .append_pair("fingerprint", &payload.fingerprint)
        .append_pair("invite", &payload.token)
        .finish();
    url.set_fragment(Some(&secret));
    Ok(url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FINGERPRINT: &str = "abcdefghijklmnopqrstuvwxyzABCDEF0123456789_-";
    const TOKEN: &str = "ZYXWVUTSRQPONMLKJIHGFEDCBA9876543210abcd";

    fn link(api: &str) -> String {
        format!(
            "https://codebot.example/join?api={}&server=0b6f6d6e-1c1a-4b6f-9a3e-0e8c4c1f2a3b&fingerprint={FINGERPRINT}&invite={TOKEN}",
            url::form_urlencoded::byte_serialize(api.as_bytes()).collect::<String>()
        )
    }

    #[test]
    fn parses_canonical_links() {
        let payload = parse_invite_url(&link("https://team-abcdef-abcdefgh-host.codebot.example/"), &InviteOptions::default()).unwrap();
        assert_eq!(payload.token, TOKEN);
        assert_eq!(parse_invite_url("nope", &InviteOptions::default()).unwrap_err(), "Enter a valid CodeBot invitation link.");
        assert_eq!(parse_invite_url(&link("http://localhost:3000/"), &InviteOptions::default()).unwrap_err(), INVALID);
        let development = InviteOptions { allow_local_development_api_url: true, self_hosted_api_origin: None };
        assert!(parse_invite_url(&link("http://localhost:3000/"), &development).is_ok());
        assert!(parse_invite_url(&format!("{}&x=1", link("https://api.codebot.example/")), &InviteOptions::default()).is_err());
    }

    #[test]
    fn a_web_link_names_the_account_service_by_its_own_address() {
        let own = InviteOptions { allow_local_development_api_url: false, self_hosted_api_origin: Some("https://account.example.test".into()) };
        let payload = InvitePayload {
            api_url: "https://account.example.test/".into(),
            server_id: "0b6f6d6e-1c1a-4b6f-9a3e-0e8c4c1f2a3b".into(),
            fingerprint: FINGERPRINT.into(),
            token: TOKEN.into(),
        };
        let link = create_web_invite_url(&payload, &own).unwrap();
        assert!(link.starts_with("https://account.example.test/join#server=0b6f6d6e"), "{link}");
        assert_eq!(create_invite_url(&payload, &own).unwrap(), link, "a server link opens the join page");
        assert_eq!(parse_invite_url(&link, &own).unwrap(), payload);
        assert!(parse_invite_url(&link, &InviteOptions::default()).is_err(), "another account service");
        let evil = link.replace("account.example.test", "evil.example.test");
        for bad in [
            evil,
            format!("{link}&api=https%3A%2F%2Fevil.example.test%2F"),
            format!("{link}&invite={TOKEN}"),
            link.replace("/join#", "/other#"),
            link.replace("/join#", "/join?api=x#"),
            link.replace("https://account", "https://user:secret@account"),
            link.replace("https:", "http:"),
            link.replace("&invite=", "&token="),
        ] {
            assert!(parse_invite_url(&bad, &own).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_pasted_link_may_have_other_text_around_it() {
        let own = InviteOptions { allow_local_development_api_url: false, self_hosted_api_origin: Some("https://account.example.test".into()) };
        let payload = InvitePayload {
            api_url: "https://account.example.test/".into(),
            server_id: "0b6f6d6e-1c1a-4b6f-9a3e-0e8c4c1f2a3b".into(),
            fingerprint: FINGERPRINT.into(),
            token: TOKEN.into(),
        };
        let web = create_invite_url(&payload, &own).unwrap();
        let app = write_payload(Url::parse("codebot://join").unwrap(), &payload);
        for link in [web, app] {
            for pasted in [
                format!("  {link}\n"),
                format!("<{link}>"),
                format!("\u{201c}{link}\u{201d}"),
                format!("({link})."),
                format!("{link}, thanks"),
                format!("Look at https://example.com first. Join here: {link}\nSee you!"),
                link.replace('&', "&amp;"),
                format!("\u{200b}{link}\u{200b}"),
            ] {
                assert_eq!(parse_pasted_invite(&pasted, &own).as_ref(), Ok(&payload), "{pasted}");
            }
        }
        assert_eq!(parse_pasted_invite("hello", &own).unwrap_err(), "Enter a valid CodeBot invitation link.");
        assert_eq!(parse_pasted_invite("see https://example.com/join now", &own).unwrap_err(), INVALID);
        let evil = create_invite_url(&payload, &own).unwrap().replace("account.example.test", "evil.example.test");
        assert!(parse_pasted_invite(&format!("<{evil}>"), &own).is_err(), "another account service");
    }

    #[test]
    fn creates_links_again() {
        let payload = parse_invite_url(&link("https://api.codebot.example/"), &InviteOptions::default()).unwrap();
        assert_eq!(create_invite_url(&payload, &InviteOptions::default()).unwrap(), link("https://api.codebot.example/"));
    }
}
