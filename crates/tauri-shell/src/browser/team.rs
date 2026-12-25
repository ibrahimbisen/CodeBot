//! The app's browser for the Team API peers (`options.browser` and `options.browserView` of the TS host): the port
//! [`TeamBrowser`] of `codebot_host` over the browser service of this app. Each call runs as its own task on the app's
//! runtime, as the renderer's browser calls do (see [`super::call`]).
use std::sync::Arc;

use codebot_browser::app::{BrowserApp, ControlHolder};
use codebot_browser::app::inputs::{self, NavigateInput, OpenInput};
use codebot_browser::app::remote::{RemoteViewEvent, RemoteViewOptions};
use codebot_browser::app::text::{AppError, source_text};
use codebot_host::api_routes::ServiceFailure;
use codebot_host::api_routes::browser::{ControlEnded, StartedView, TabAction, TabHolder, TeamBrowser, ViewEvent, ViewOptions};
use codebot_host::ports::BoxFuture;
use serde_json::Value;
use tokio::sync::mpsc;

use super::service::Service;

pub(super) struct TeamPort(pub(super) Arc<Service>);

/// Why the browser refused, for the person on the other computer. That a page does not open or that a tab is gone is no
/// fault of the host, so these reasons go out as they are.
fn failed(error: AppError) -> ServiceFailure {
    let message = codebot_runtime::redaction::redact_text(&error.message);
    if message.starts_with("Unknown browser tab: ") || message.starts_with("Browser tab was closed: ") {
        return ServiceFailure::Input(source_text("error.backend.browserTabNotFound", &[]));
    }
    if message.starts_with("Navigation failed: net::") {
        return ServiceFailure::Input(message);
    }
    ServiceFailure::Failed(message)
}

fn member(holder: TabHolder) -> ControlHolder {
    ControlHolder::Member { member_id: holder.member_id, session_id: holder.session_id }
}

impl TeamPort {
    /// Runs `work` with the browser service in a task of the app's runtime.
    fn run<T, F, Fut>(&self, work: F) -> BoxFuture<'_, Result<T, ServiceFailure>>
    where
        T: Send + 'static,
        F: FnOnce(Arc<BrowserApp>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T, AppError>> + Send + 'static,
    {
        let browser = Arc::clone(&self.0);
        Box::pin(async move {
            let task = tauri::async_runtime::spawn(async move { work(browser.app().await).await });
            match task.await {
                Ok(answer) => answer.map_err(failed),
                Err(error) => Err(ServiceFailure::Failed(error.to_string())),
            }
        })
    }

    fn read(&self, read: fn(&BrowserApp) -> Value) -> BoxFuture<'_, Value> {
        let answer = self.run(move |service| async move { Ok(read(&service)) });
        Box::pin(async move { answer.await.unwrap_or(Value::Null) })
    }
}

impl TeamBrowser for TeamPort {
    fn list_tabs(&self) -> BoxFuture<'_, Value> {
        self.read(BrowserApp::list_tabs)
    }

    fn display_state(&self) -> BoxFuture<'_, Value> {
        self.read(BrowserApp::display_state)
    }

    fn private_tabs(&self) -> BoxFuture<'_, Vec<String>> {
        let ids = self.read(|service| serde_json::json!(service.private_tab_ids()));
        Box::pin(async move {
            ids.await.as_array().map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
        })
    }

    fn open_private(&self, url: String) -> BoxFuture<'_, Result<String, ServiceFailure>> {
        self.run(move |service| async move {
            let tab = service.open_private(&url).await?;
            Ok(tab.get("id").and_then(Value::as_str).unwrap_or_default().to_string())
        })
    }

    fn private_tab(&self, tab_id: String) -> BoxFuture<'_, Option<String>> {
        let found = self.run(move |service| async move { Ok(service.private_tab(&tab_id)) });
        Box::pin(async move { found.await.ok().flatten() })
    }

    fn control_state(&self) -> BoxFuture<'_, Value> {
        self.read(BrowserApp::control_state)
    }

    fn open(
        &self,
        url: String,
        owner_thread_id: Option<String>,
        owner_agent_id: Option<String>,
        focus: bool,
    ) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        self.run(move |service| async move {
            service.open(OpenInput { url, owner_thread_id, owner_agent_id, focus }).await
        })
    }

    fn tab_action(&self, tab_id: String, action: TabAction) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        self.run(move |service| async move {
            let done = |_: ()| Value::Null;
            match action {
                TabAction::Activate => service.activate(&tab_id).await.map(done),
                TabAction::Back => service.navigate(NavigateInput::Direction { tab_id, back: true }).await.map(done),
                TabAction::Forward => service.navigate(NavigateInput::Direction { tab_id, back: false }).await.map(done),
                TabAction::Load(url) => service.navigate(NavigateInput::Url { tab_id, url }).await.map(done),
                TabAction::Reload => service.reload(&tab_id).await.map(done),
                TabAction::Close => service.close(&tab_id).await.map(done),
                TabAction::Preview => service.capture_preview(&tab_id).await,
            }
        })
    }

    fn start_view(&self, tab_id: String, options: ViewOptions) -> BoxFuture<'_, Result<StartedView, ServiceFailure>> {
        self.run(move |service| async move {
            let asked = RemoteViewOptions {
                frame_box: options.frame_box,
                viewport: options.viewport,
                cursor: options.cursor,
                files: options.files,
            };
            let view = service.start_remote_view(&tab_id, asked).await?;
            let (tx, rx) = mpsc::unbounded_channel();
            if options.page_copy {
                let copies = tx.clone();
                let service = Arc::clone(&service);
                let view_id = view.id;
                tauri::async_runtime::spawn(async move {
                    while !copies.is_closed() && service.remote_view_open(view_id) {
                        match service.remote_view_page_copy(view_id).await {
                            Ok(Some(text)) => {
                                if copies.send(ViewEvent::PageCopied(text)).is_err() {
                                    break;
                                }
                            }
                            Ok(None) => tokio::time::sleep(std::time::Duration::from_millis(50)).await,
                            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(500)).await,
                        }
                    }
                });
            }
            let mut events = view.events;
            tauri::async_runtime::spawn(async move {
                while let Some(event) = events.recv().await {
                    let event = match event {
                        RemoteViewEvent::Frame(frame) => {
                            let (width, height) = (frame.width, frame.height);
                            ViewEvent::Frame { width, height, image: frame }
                        }
                        RemoteViewEvent::Dialog(dialog) => ViewEvent::Dialog(dialog),
                        RemoteViewEvent::Ended(reason) => ViewEvent::Ended(reason),
                        RemoteViewEvent::Cursor(cursor) => ViewEvent::Cursor(cursor),
                        RemoteViewEvent::FileChooser { id, multiple, folder } => ViewEvent::FileChooser { id, multiple, folder },
                    };
                    if tx.send(event).is_err() {
                        break;
                    }
                }
            });
            Ok((view.id, rx))
        })
    }

    fn stop_view(&self, view_id: u64) -> BoxFuture<'_, ()> {
        let stopped = self.run(move |service| async move {
            service.stop_remote_view(view_id).await;
            Ok(())
        });
        Box::pin(async move {
            let _ = stopped.await;
        })
    }

    fn check_view_input(&self, input: &Value) -> bool {
        inputs::decode_view_input(input).is_ok()
    }

    fn view_input(&self, view_id: u64, input: Value, frame: Option<(u32, u32)>) -> BoxFuture<'_, Result<(), ServiceFailure>> {
        self.run(move |service| async move { service.remote_view_input(view_id, &input, frame).await })
    }

    fn view_copy(&self, view_id: u64, max: usize) -> BoxFuture<'_, Result<Option<String>, ServiceFailure>> {
        self.run(move |service| async move { service.remote_view_copy(view_id, max).await })
    }

    fn view_context_menu(&self, view_id: u64, fraction: (f64, f64), frame: (u32, u32)) -> BoxFuture<'_, Result<Value, ServiceFailure>> {
        self.run(move |service| async move { service.remote_view_context_menu(view_id, fraction, frame).await })
    }

    fn take_user_control(&self, tab_id: String, holder: TabHolder) -> BoxFuture<'_, Result<(), ServiceFailure>> {
        self.run(move |service| async move { service.take_control(&tab_id, member(holder)).await })
    }

    fn release_user_control(&self, tab_id: String) -> BoxFuture<'_, ()> {
        let released = self.run(move |service| async move {
            service.release_control(&tab_id).await;
            Ok(())
        });
        Box::pin(async move {
            let _ = released.await;
        })
    }

    /// A browser that did not start yet holds nothing, so it stays off.
    fn release_member_control(&self, ended: ControlEnded) -> BoxFuture<'_, ()> {
        let started = self.0.started().cloned();
        Box::pin(async move {
            let Some(service) = started else { return };
            let released = tauri::async_runtime::spawn(async move {
                service
                    .release_control_where(|tab, holder| match holder {
                        ControlHolder::Local => false,
                        ControlHolder::Member { member_id, session_id } => {
                            ended(tab, &TabHolder { member_id: member_id.clone(), session_id: session_id.clone() })
                        }
                    })
                    .await;
            });
            let _ = released.await;
        })
    }

    fn start_teach(&self, tab_id: String, holder: TabHolder) -> BoxFuture<'_, Result<(), ServiceFailure>> {
        self.run(move |service| async move { service.start_teach(&tab_id, member(holder)).await })
    }

    fn stop_teach(&self, tab_id: String, holder: TabHolder, save: bool) -> BoxFuture<'_, Value> {
        let stopped = self.run(move |service| async move { Ok(service.stop_teach(&tab_id, &member(holder), save).await) });
        Box::pin(async move { stopped.await.unwrap_or_else(|_| Value::Array(Vec::new())) })
    }

    fn stop_loading(&self, tab_id: String) -> BoxFuture<'_, Result<(), ServiceFailure>> {
        self.run(move |service| async move { service.stop(&tab_id).await })
    }

    fn answer_permission(&self, answer: Value) -> BoxFuture<'_, Result<(), ServiceFailure>> {
        let decoded = inputs::decode_permission_answer(&answer);
        Box::pin(async move {
            let answer = decoded.map_err(|error| ServiceFailure::Input(error.message))?;
            self.run(move |service| async move { service.answer_permission(answer).await }).await
        })
    }

    fn answer_http_sign_in(&self, answer: Value) -> BoxFuture<'_, Result<(), ServiceFailure>> {
        let decoded = inputs::parse_http_sign_in_answer(&answer);
        Box::pin(async move {
            let answer = decoded.map_err(|error| ServiceFailure::Input(error.message))?;
            self.run(move |service| async move { service.answer_http_sign_in(answer).await }).await
        })
    }

    fn import_sign_in(&self, tab_id: String, cookies: Vec<Value>, storage: Option<Value>) -> BoxFuture<'_, Result<(u64, u64), ServiceFailure>> {
        self.run(move |service| async move { service.import_sign_in(&tab_id, &cookies, storage.as_ref()).await })
    }

    fn set_visible(&self, request: Value) -> BoxFuture<'_, Result<(), ServiceFailure>> {
        let decoded = inputs::parse_visibility(&request);
        Box::pin(async move {
            let visibility = decoded.map_err(|error| ServiceFailure::Input(error.message))?;
            self.run(move |service| async move {
                service.set_visible(visibility).await;
                Ok(())
            })
            .await
        })
    }

    fn view_dialog(&self, view_id: u64, dialog_id: String, accept: bool) -> BoxFuture<'_, Result<(), ServiceFailure>> {
        self.run(move |service| async move { service.remote_view_dialog(view_id, &dialog_id, accept).await })
    }

    fn view_keep_file(&self, view_id: u64, name: String, bytes: Vec<u8>) -> BoxFuture<'_, Result<String, ServiceFailure>> {
        self.run(move |service| async move { service.remote_view_keep_file(view_id, name, bytes).await })
    }

    fn view_files(&self, view_id: u64, chooser_id: String, files: Vec<String>) -> BoxFuture<'_, Result<(), ServiceFailure>> {
        self.run(move |service| async move {
            service.remote_view_files(view_id, &chooser_id, &files);
            Ok(())
        })
    }

    fn view_drop(&self, view_id: u64, fraction: (f64, f64), frame: (u32, u32), files: Vec<String>) -> BoxFuture<'_, Result<(), ServiceFailure>> {
        self.run(move |service| async move {
            service.remote_view_drop(view_id, fraction, frame, &files);
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_person_on_another_computer_reads_why_a_page_or_a_tab_does_not_open() {
        let shown = |text: &str| match failed(AppError::new(text)) {
            ServiceFailure::Input(text) => text,
            _ => String::new(),
        };
        let unknown_site = "Navigation failed: net::ERR_NAME_NOT_RESOLVED";
        assert_eq!(shown(unknown_site), unknown_site);
        for gone in ["Unknown browser tab: t1", "Browser tab was closed: t1"] {
            assert_eq!(shown(gone), "Browser tab not found.");
        }
        assert_eq!(shown("EACCES: permission denied, open '/a/b.json'"), "");
    }
}
