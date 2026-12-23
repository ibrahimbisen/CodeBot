use std::future::Future;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use secret_service::{EncryptionType, SecretService};

pub use crate::safe_storage::keyring::NO_ANSWER;

pub const ANSWER_LIMIT: Duration = Duration::from_secs(6);
pub const PROMPT_LIMIT: Duration = Duration::from_secs(60);
const SILENCE_REMEMBERED: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    Silent,
    Failed(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Silent => formatter.write_str(NO_ANSWER),
            Self::Failed(reason) => formatter.write_str(reason),
        }
    }
}

#[derive(Debug, Clone)]
enum Route {
    UserBus(String),
    Silent(Instant),
}

static ROUTE: Mutex<Option<Route>> = Mutex::new(None);

fn route() -> Option<Route> {
    ROUTE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

fn remember(route: Route) {
    *ROUTE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(route);
}

pub async fn within<T>(limit: Duration, work: impl Future<Output = T>) -> Result<T, Refusal> {
    tokio::time::timeout(limit, work).await.map_err(|_| Refusal::Silent)
}

pub fn user_bus_address(variable: impl Fn(&str) -> Option<String>, user: Option<u32>) -> Option<String> {
    let folder = variable("XDG_RUNTIME_DIR")
        .filter(|folder| !folder.is_empty())
        .or_else(|| user.map(|user| format!("/run/user/{user}")))?;
    let socket = Path::new(&folder).join("bus");
    if !socket.exists() {
        return None;
    }
    let address = format!("unix:path={}", socket.display());
    let session = variable("DBUS_SESSION_BUS_ADDRESS").unwrap_or_default();
    (session.split(',').next() != Some(address.as_str())).then_some(address)
}

#[cfg(unix)]
fn own_user() -> Option<u32> {
    std::os::unix::fs::MetadataExt::uid(&std::fs::metadata("/proc/self").ok()?).into()
}

#[cfg(not(unix))]
fn own_user() -> Option<u32> {
    None
}

async fn connect_on(address: Option<&str>) -> Result<SecretService<'static>, String> {
    let connection = match address {
        Some(address) => zbus::connection::Builder::address(address).map_err(|error| error.to_string())?.build().await,
        None => zbus::Connection::session().await,
    }
    .map_err(|error| error.to_string())?;
    SecretService::connect_with_existing(EncryptionType::Dh, connection).await.map_err(|error| error.to_string())
}

pub async fn connect() -> Result<SecretService<'static>, Refusal> {
    match route() {
        Some(Route::UserBus(address)) => {
            return within(ANSWER_LIMIT, connect_on(Some(&address))).await?.map_err(Refusal::Failed);
        }
        Some(Route::Silent(since)) if since.elapsed() < SILENCE_REMEMBERED => return Err(Refusal::Silent),
        _ => {}
    }
    if let Ok(answer) = within(ANSWER_LIMIT, connect_on(None)).await {
        return answer.map_err(Refusal::Failed);
    }
    if let Some(address) = user_bus_address(|name| std::env::var(name).ok(), own_user())
        && let Ok(Ok(service)) = within(ANSWER_LIMIT, connect_on(Some(&address))).await
    {
        tracing::warn!("The password store of this session bus does not answer. CodeBot uses the one of the user bus.");
        remember(Route::UserBus(address));
        return Ok(service);
    }
    tracing::warn!("The password store does not answer.");
    remember(Route::Silent(Instant::now()));
    Err(Refusal::Silent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_user_bus_is_the_fallback_only_when_it_is_another_bus() {
        let folder = tempfile::tempdir().unwrap();
        let runtime = folder.path().to_str().unwrap().to_owned();
        let socket = folder.path().join("bus");
        let expected = format!("unix:path={}", socket.display());
        let environment = |session: &str| {
            let (runtime, session) = (runtime.clone(), session.to_owned());
            move |name: &str| match name {
                "XDG_RUNTIME_DIR" => Some(runtime.clone()),
                "DBUS_SESSION_BUS_ADDRESS" => Some(session.clone()),
                _ => None,
            }
        };
        assert_eq!(user_bus_address(environment("unix:path=/tmp/private"), None), None, "no socket");
        std::fs::write(&socket, b"").unwrap();
        assert_eq!(user_bus_address(environment("unix:path=/tmp/private,guid=1"), None), Some(expected.clone()));
        assert_eq!(user_bus_address(environment(&format!("{expected},guid=2")), None), None);
    }

    #[tokio::test]
    async fn a_call_without_an_answer_ends_at_the_limit() {
        let never = std::future::pending::<()>();
        assert_eq!(within(Duration::from_millis(20), never).await, Err(Refusal::Silent));
    }
}
