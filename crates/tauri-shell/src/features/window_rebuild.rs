use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};

use super::{lifecycle, remote_window, renderer_recovery};
use crate::{overlays, shell};

const CLOSE_LIMIT: Duration = Duration::from_secs(10);
const CLOSE_STEP: Duration = Duration::from_millis(50);
const OPEN_WAITS: [Duration; 4] =
    [Duration::ZERO, Duration::from_secs(5), Duration::from_secs(20), Duration::from_secs(60)];
const OPEN_WAIT_LATER: Duration = Duration::from_secs(300);

static RUNS: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    BrowserEnded,
    PageStaysFrozen,
    PageDidNotStart,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Shown {
    hidden: bool,
    minimized: bool,
    focused: bool,
    chats: Vec<(String, String)>,
}

pub fn runs() -> bool {
    RUNS.load(Ordering::SeqCst)
}

pub fn start(app: &AppHandle, why: Why) {
    if lifecycle::quitting(app) || !shell::started(app) || RUNS.swap(true, Ordering::SeqCst) {
        return;
    }
    tracing::warn!(?why, "The windows are made again. The agents keep working.");
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        rebuild(&app, why).await;
        RUNS.store(false, Ordering::SeqCst);
    });
}

pub fn start_later(app: &AppHandle, label: &str, wait: Duration) {
    let (app, label) = (app.clone(), label.to_owned());
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(wait).await;
        if renderer_recovery::page_stopped(&app, &label) {
            start(&app, Why::PageDidNotStart);
        }
    });
}

async fn rebuild(app: &AppHandle, why: Why) {
    let Some(shown) = on_main(app, close_all_windows(why)).await else { return };
    let deadline = Instant::now() + CLOSE_LIMIT;
    while app.windows().keys().any(|label| made_again(label)) && Instant::now() < deadline {
        tokio::time::sleep(CLOSE_STEP).await;
    }
    for wait in OPEN_WAITS.into_iter().chain(std::iter::repeat(OPEN_WAIT_LATER)) {
        tokio::time::sleep(wait).await;
        if lifecycle::quitting(app) {
            return;
        }
        let again = shown.clone();
        match on_main(app, move |app| open_again(app, &again)).await {
            Some(Ok(())) => {
                tracing::info!("The windows are there again.");
                return;
            }
            Some(Err(error)) => tracing::error!(%error, "The main window could not be made again. The next try follows."),
            None => return,
        }
    }
}

async fn on_main<T: Send + 'static>(app: &AppHandle, work: impl FnOnce(&AppHandle) -> T + Send + 'static) -> Option<T> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let handle = app.clone();
    app.run_on_main_thread(move || {
        let _ = sender.send(work(&handle));
    })
    .ok()?;
    receiver.await.ok()
}

fn made_again(label: &str) -> bool {
    shell::zooms(label)
}

fn ends_with_the_browser(label: &str, why: Why) -> bool {
    made_again(label) || (why == Why::BrowserEnded && label != super::start_recovery::LABEL)
}

fn close_all_windows(why: Why) -> impl FnOnce(&AppHandle) -> Shown + Send + 'static {
    move |app| {
        super::flush_window_state(app);
        crate::live_pages::page_windows::save_all(app);
        remote_window::save_all(app);
        let main = app.get_window(shell::MAIN_LABEL);
        let is = |read: fn(&tauri::Window) -> tauri::Result<bool>, otherwise| {
            main.as_ref().and_then(|window| read(window).ok()).unwrap_or(otherwise)
        };
        let windows = app.windows();
        let shown = Shown {
            hidden: !is(tauri::Window::is_visible, true),
            minimized: is(tauri::Window::is_minimized, false),
            focused: is(tauri::Window::is_focused, false),
            chats: windows
                .keys()
                .filter(|label| label.starts_with(shell::CHAT_PREFIX))
                .filter_map(|label| chat_of(&renderer_recovery::known_url(app, label)?))
                .collect(),
        };
        for (label, window) in windows {
            if ends_with_the_browser(&label, why)
                && let Err(error) = window.destroy()
            {
                tracing::warn!(%error, %label, "A window was not closed before it is made again.");
            }
        }
        shown
    }
}

fn chat_of(url: &url::Url) -> Option<(String, String)> {
    let value = |name: &str| url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.into_owned());
    (value("window")? == "chat").then_some(())?;
    Some((value("server")?, value("agent")?))
}

fn open_again(app: &AppHandle, shown: &Shown) -> Result<(), String> {
    let main = shell::open_main_window(app).map_err(|error| error.to_string())?;
    if shown.minimized {
        let _ = main.minimize();
    } else if shown.hidden {
        let _ = main.hide();
    } else if shown.focused && !shell::test_mode() {
        let _ = main.set_focus();
    }
    for (server, agent) in &shown.chats {
        if let Err(error) = shell::open_chat_window(app, server, agent) {
            tracing::warn!(%error, "A chat window could not be made again.");
        }
    }
    overlays::open_again(app);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chat_window_opens_again_with_its_server_and_agent() {
        let url = |text: &str| url::Url::parse(text).unwrap();
        let chat = url("http://tauri.localhost/index.html?mode=app&window=chat&server=a%20b&agent=c-1");
        assert_eq!(chat_of(&chat), Some(("a b".to_owned(), "c-1".to_owned())));
        assert_eq!(chat_of(&url("http://tauri.localhost/index.html?mode=app")), None);
        assert_eq!(chat_of(&url("http://tauri.localhost/index.html?window=remote&server=a&agent=b")), None);
    }

    #[test]
    fn the_connection_page_stays_while_the_browser_lives() {
        for label in ["main", "chat-a", "page-window-1", "remote-window-1"] {
            assert!(ends_with_the_browser(label, Why::PageStaysFrozen), "{label}");
        }
        assert!(!ends_with_the_browser("team-webrtc", Why::PageStaysFrozen));
        assert!(ends_with_the_browser("team-webrtc", Why::BrowserEnded));
        assert!(!ends_with_the_browser("start-recovery", Why::BrowserEnded));
    }
}
