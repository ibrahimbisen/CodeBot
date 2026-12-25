//! The watch for an app window's page that does not answer: a small script every `PING_INTERVAL` while the window
//! shows. After `MISSES_TO_END` pings in a row without an answer the page's content process ends, and
//! `renderer_recovery` loads the page again. A busy page answers between its tasks, so only a page that answers nothing
//! for 2 minutes is ended. A sleep of the computer starts the count again. It also writes to the log when the main
//! thread does not answer, because then no page gets a message of the shell.
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use tauri::{AppHandle, Manager};

use super::renderer_recovery;

const PING_INTERVAL: Duration = Duration::from_secs(30);
const SLEPT_AFTER: Duration = Duration::from_secs(45);
const MISSES_TO_END: u32 = 4;

#[derive(Default)]
struct Page {
    answered: Arc<AtomicBool>,
    asked: bool,
    misses: u32,
}

impl Page {
    fn next_ping(&mut self) -> bool {
        let silent = self.asked && !self.answered.swap(false, Ordering::SeqCst);
        self.misses = if silent { self.misses + 1 } else { 0 };
        self.asked = self.misses < MISSES_TO_END;
        self.asked
    }
}

#[derive(Default)]
struct Pages(Mutex<HashMap<String, Page>>);

impl Pages {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Page>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub fn start(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let pages = Arc::new(Pages::default());
        let main_thread_waits = Arc::new(AtomicBool::new(false));
        let mut ticked_at = SystemTime::now();
        let mut blocked_since: Option<Instant> = None;
        loop {
            tokio::time::sleep(PING_INTERVAL).await;
            let slept = ticked_at.elapsed().is_ok_and(|gap| gap > SLEPT_AFTER);
            ticked_at = SystemTime::now();
            if slept {
                pages.lock().clear();
                blocked_since = None;
                continue;
            }
            if main_thread_waits.load(Ordering::SeqCst) {
                let since = blocked_since.get_or_insert_with(Instant::now);
                tracing::warn!(
                    seconds = (since.elapsed() + PING_INTERVAL).as_secs(),
                    "The main thread does not answer. No window and no connection gets a message."
                );
                continue;
            }
            if blocked_since.take().is_some() {
                tracing::warn!("The main thread answers again.");
            }
            main_thread_waits.store(true, Ordering::SeqCst);
            let (handle, pages, waits) = (app.clone(), pages.clone(), main_thread_waits.clone());
            let _ = app.run_on_main_thread(move || {
                waits.store(false, Ordering::SeqCst);
                ping(&handle, &pages);
            });
        }
    });
}

fn ping(app: &AppHandle, pages: &Pages) {
    for (label, window) in app.webview_windows() {
        if !renderer_recovery::recovers(&label) {
            continue;
        }
        let shows = crate::shell::test_mode()
            || (window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(true));
        let mut pages = pages.lock();
        if !shows || renderer_recovery::page_stopped_or_loading(app, &label) {
            pages.remove(&label);
            continue;
        }
        let page = pages.entry(label.clone()).or_default();
        let misses = page.misses;
        let asks = page.next_ping();
        // A stop that ends on its own must also be in the log, or nothing shows it later.
        if page.misses == 1 {
            tracing::warn!(window = %label, "The page of a window did not answer for 30 seconds.");
        } else if page.misses == 0 && misses > 0 {
            tracing::warn!(window = %label, seconds = u64::from(misses) * PING_INTERVAL.as_secs(), "The page of a window answers again.");
        }
        if asks {
            let answered = page.answered.clone();
            if let Err(error) = window.eval_with_callback("1", move |_| answered.store(true, Ordering::SeqCst)) {
                tracing::debug!(window = %label, %error, "The page was not asked");
            }
        } else {
            pages.remove(&label);
            tracing::warn!(window = %label, "The page of a window does not answer. It starts again.");
            renderer_recovery::end_stuck_page(app, &label);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_is_ended_only_after_four_silent_pings_in_a_row() {
        let mut page = Page::default();
        assert!(page.next_ping());
        for _ in 0..3 {
            assert!(page.next_ping());
        }
        page.answered.store(true, Ordering::SeqCst);
        assert!(page.next_ping());
        assert_eq!(page.misses, 0);
        for _ in 0..3 {
            assert!(page.next_ping());
        }
        assert!(!page.next_ping());
    }
}
