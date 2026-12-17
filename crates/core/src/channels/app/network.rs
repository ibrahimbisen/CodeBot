//! `app:get-remote-network-route`, `app:set-remote-network-route` (`app-handlers.ts`) and `isTailscaleConnected`
//! (`src/main/private-network-detection.ts`).
use super::plain;
use crate::app_prefs::Preference;
use codebot_app_services::AppServices;
use codebot_bridge::protocol::RpcError;
use serde_json::{Value, json};
use std::sync::Arc;

/// `REMOTE_NETWORK_ROUTES`.
pub const ROUTES: [&str; 2] = ["codebot", "private"];
/// `TAILSCALE_IPV6_PREFIX`: the IPv6 range of a tailnet.
const TAILSCALE_IPV6_PREFIX: &str = "fd7a:115c:a1e0:";

/// `parseRemoteNetworkRoutePreference`.
pub fn parse_route(input: &Value) -> Result<Value, String> {
    let route = input.as_object().and_then(|record| crate::app_prefs::one_of(&ROUTES, record.get("route")));
    route.map(|route| json!({ "route": route })).ok_or_else(|| "The network route is required.".to_owned())
}

/// `isTailscaleConnected()`: an address of the tailnet's IPv6 range on a network interface of this computer. Node's
/// `networkInterfaces()` has no counterpart without a new crate here, so the system's own listing is read
/// (`ifconfig` or `ip`; `ipconfig` on Windows).
pub fn tailscale_connected() -> bool {
    let listings: &[(&str, &[&str])] = if cfg!(windows) {
        &[("ipconfig", &[])]
    } else {
        &[("/sbin/ifconfig", &["-a"]), ("ifconfig", &["-a"]), ("ip", &["-6", "addr"])]
    };
    listings.iter().find_map(|(command, args)| {
        let mut listing = std::process::Command::new(command);
        codebot_bridge::process::hide_console(&mut listing);
        let output = listing.args(*args).stdin(std::process::Stdio::null()).output().ok()?;
        output.status.success().then(|| has_tailnet_address(&String::from_utf8_lossy(&output.stdout)))
    }) == Some(true)
}

/// A listing of the interfaces has an address of the tailnet (any case, as `address.toLowerCase()`).
pub fn has_tailnet_address(listing: &str) -> bool {
    listing.to_lowercase().split(|c: char| c.is_whitespace() || c == '/' || c == '%').any(|word| {
        let word = word.strip_prefix("addr:").unwrap_or(word);
        word.starts_with(TAILSCALE_IPV6_PREFIX)
    })
}

async fn connected() -> bool {
    tokio::task::spawn_blocking(tailscale_connected).await.unwrap_or(false)
}

fn with_tailscale(mut value: Value, connected: bool) -> Value {
    value["tailscaleConnected"] = json!(connected);
    value
}

/// `{ ...remoteNetworkRoute.get(), tailscaleConnected }`.
pub async fn get_route(route: Arc<Preference>) -> Result<Value, RpcError> {
    let kept = tokio::task::spawn_blocking(move || route.get()).await.map_err(|error| RpcError::internal(error.to_string()))?;
    Ok(with_tailscale(kept.map_err(RpcError::internal)?, connected().await))
}

/// The new route is saved and the host listens on it; when that fails, the previous route is saved again and the
/// error is the answer.
pub async fn set_route(route: Arc<Preference>, services: AppServices, params: Value) -> Result<Value, RpcError> {
    let parsed = parse_route(&params).map_err(plain)?;
    let previous = route.get().map_err(RpcError::internal)?;
    let saved = route.set(parsed).await.map_err(RpcError::internal)?;
    if let Err(error) = services.host().apply_network_route().await {
        route.set(previous).await.map_err(RpcError::internal)?;
        return Err(error.into());
    }
    Ok(with_tailscale(saved, connected().await))
}
