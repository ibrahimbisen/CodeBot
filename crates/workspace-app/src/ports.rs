//! What these channels need from outside the core, each with the answer of an app that does not have it yet:
//! - [`FolderPicker`]: `pickFolder` of `src/main/folder-dialog.ts` on the shell's open dialog
//!   (`AppServices::shell().show_open_dialog`, owner CORE3; not ready until the shell installs its effects).
//! - [`ProjectContexts`]: `agentProjectContext(agentId)` of `src/backend/projects/project-context.ts`. Until the
//!   projects set their source (`setAgentProjectContextSource`), no agent is in a project (the TS default `() => null`).
//! - [`MemberFolders`]: `ChannelStore.memberFolders(agentId)`, the folders of the channels that the agent is in
//!   (`setChannelFolderSource` of `workspace-sandbox.ts`).
//!
//! In the app, the groups share one of each through `Context::shared` of `crates/core/src/channels/`: the agent
//! folders, the channel folders and the projects' folder choice (`projects:choose-folder`) use the same
//! `FolderPicker`, and the projects set the source of the same `ProjectContexts`.
use codebot_app_services::{ServiceError, ShellEffects};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

/// `pickFolder(mainWindow, options)`: one folder dialog of the app at a time. While one is open, another call answers
/// "none" (as a cancelled dialog) at once.
#[derive(Default)]
pub struct FolderPicker {
    picking: AtomicBool,
}

/// `{ title, properties, defaultPath? }`: the options of `dialog.showOpenDialog`, in the order of the TS handlers.
pub fn folder_dialog(title: &str, create_directories: bool, default_path: Option<&str>) -> Value {
    let properties: &[&str] =
        if create_directories { &["openDirectory", "createDirectory"] } else { &["openDirectory"] };
    let mut options = json!({ "title": title, "properties": properties });
    if let (Some(path), Some(fields)) = (default_path, options.as_object_mut()) {
        fields.insert("defaultPath".into(), Value::from(path));
    }
    options
}

impl FolderPicker {
    /// The chosen folder, or `None` when the user cancelled or another folder dialog is open. The dialog runs to its
    /// end even when the caller goes away (an Electron promise); the next dialog can open when it closes.
    pub async fn pick(
        self: &Arc<Self>,
        shell: Arc<dyn ShellEffects>,
        options: Value,
    ) -> Result<Option<String>, ServiceError> {
        if self.picking.swap(true, Ordering::SeqCst) {
            return Ok(None);
        }
        let picker = Arc::clone(self);
        let dialog = tokio::spawn(async move {
            let answer = shell.show_open_dialog(options).await;
            picker.picking.store(false, Ordering::SeqCst);
            answer
        });
        let answer = match dialog.await {
            Ok(answer) => answer?,
            Err(error) => {
                self.picking.store(false, Ordering::SeqCst);
                std::panic::resume_unwind(error.into_panic())
            }
        };
        // `result.canceled ? undefined : result.filePaths[0]`.
        if answer.get("canceled").is_some_and(truthy) {
            return Ok(None);
        }
        Ok(answer.get("filePaths").and_then(|paths| paths.get(0)).and_then(Value::as_str).map(str::to_owned))
    }

    /// A dialog is open (tests).
    pub fn is_picking(&self) -> bool {
        self.picking.load(Ordering::SeqCst)
    }
}

/// JavaScript truthiness of a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0 && !number.is_nan()),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `agentProjectContext(agentId)`: `{ projectId, projectName, mainFolder, workspace, folders, accessLevel, replyRule,
/// instructions }` of the agent's project, or `None`.
pub type ProjectContextSource = Arc<dyn Fn(&str) -> Option<Value> + Send + Sync>;

/// The source of the agents' project contexts (`setAgentProjectContextSource`), and whether the projects are read.
#[derive(Default)]
pub struct ProjectContexts(RwLock<Option<ProjectContextSource>>, AtomicBool);

impl ProjectContexts {
    /// `setAgentProjectContextSource(source)` (the projects, when they start).
    pub fn set(&self, source: ProjectContextSource) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Some(source);
    }

    /// `setAgentProjectContextSource(() => null)` (the projects, when they stop).
    pub fn clear(&self) {
        self.1.store(false, Ordering::SeqCst);
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The projects started (they read their records): an agent without a context is in no project.
    pub fn mark_ready(&self) {
        self.1.store(true, Ordering::SeqCst);
    }

    /// The source is set and the projects started ([`ProjectContexts::mark_ready`]), and they have not stopped.
    pub fn is_ready(&self) -> bool {
        self.1.load(Ordering::SeqCst) && self.0.read().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    pub fn is_loading(&self) -> bool {
        !self.1.load(Ordering::SeqCst) && self.0.read().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    /// `agentProjectContext(agentId)`.
    pub fn context_of(&self, agent_id: &str) -> Option<Value> {
        let source = self.0.read().unwrap_or_else(PoisonError::into_inner).clone()?;
        source(agent_id).filter(|context| !context.is_null())
    }
}

/// `ChannelStore.memberFolders(agentId)`: the folders of the channels that the agent is a member of. Blocks (the
/// app database).
pub type MemberFolders = Arc<dyn Fn(&str) -> Result<Vec<String>, ServiceError> + Send + Sync>;

/// No channel folders.
pub fn no_member_folders() -> MemberFolders {
    Arc::new(|_| Ok(Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Mutex;
    use tokio::sync::oneshot;

    /// An open dialog that answers when the test says so.
    struct HeldDialog {
        shown: Mutex<Vec<Value>>,
        answer: Mutex<Option<oneshot::Receiver<Value>>>,
    }

    #[async_trait]
    impl ShellEffects for HeldDialog {
        async fn show_open_dialog(&self, options: Value) -> Result<Value, ServiceError> {
            self.shown.lock().unwrap().push(options);
            let answer = self.answer.lock().unwrap().take().expect("one dialog");
            Ok(answer.await.unwrap_or(Value::Null))
        }
    }

    #[test]
    fn the_options_of_each_dialog() {
        assert_eq!(
            folder_dialog("T", true, Some("/a/..")).to_string(),
            r#"{"title":"T","properties":["openDirectory","createDirectory"],"defaultPath":"/a/.."}"#
        );
        assert_eq!(folder_dialog("T", false, None).to_string(), r#"{"title":"T","properties":["openDirectory"]}"#);
    }

    #[tokio::test]
    async fn one_dialog_at_a_time_and_it_ends_without_its_caller() {
        let (answer, held) = oneshot::channel();
        let shell = Arc::new(HeldDialog { shown: Mutex::default(), answer: Mutex::new(Some(held)) });
        let picker = Arc::new(FolderPicker::default());
        let first = tokio::spawn({
            let (picker, shell) = (Arc::clone(&picker), Arc::clone(&shell));
            async move { picker.pick(shell, folder_dialog("one", true, None)).await }
        });
        while shell.shown.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
        // A second dialog while the first is open: none, at once, and the shell shows nothing.
        assert_eq!(picker.pick(Arc::clone(&shell) as _, folder_dialog("two", true, None)).await, Ok(None));
        assert_eq!(shell.shown.lock().unwrap().len(), 1);
        // The first caller goes away; the dialog stays open until it answers.
        first.abort();
        assert!(picker.is_picking());
        answer.send(json!({ "canceled": false, "filePaths": ["/picked"] })).unwrap();
        while picker.is_picking() {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn the_answer_of_the_dialog() {
        for (answer, picked) in [
            (json!({ "canceled": false, "filePaths": ["/a", "/b"] }), Some("/a")),
            (json!({ "canceled": true, "filePaths": ["/a"] }), None),
            (json!({ "canceled": false, "filePaths": [] }), None),
        ] {
            let (send, held) = oneshot::channel();
            send.send(answer).unwrap();
            let shell = Arc::new(HeldDialog { shown: Mutex::default(), answer: Mutex::new(Some(held)) });
            let picker = Arc::new(FolderPicker::default());
            assert_eq!(picker.pick(shell, folder_dialog("t", false, None)).await, Ok(picked.map(str::to_owned)));
            assert!(!picker.is_picking());
        }
    }

    #[tokio::test]
    async fn without_a_shell_the_dialog_is_not_ready_and_the_next_one_may_open() {
        let picker = Arc::new(FolderPicker::default());
        let shell: Arc<dyn ShellEffects> = Arc::new(codebot_app_services::NoShell);
        assert_eq!(
            picker.pick(Arc::clone(&shell), folder_dialog("t", false, None)).await,
            Err(ServiceError::not_ready())
        );
        assert!(!picker.is_picking());
    }

    #[test]
    fn no_project_until_the_projects_set_their_source() {
        let projects = ProjectContexts::default();
        assert_eq!(projects.context_of("a"), None);
        assert!(!projects.is_ready());
        projects.set(Arc::new(|agent| (agent == "a").then(|| json!({ "projectId": "p" }))));
        assert_eq!(projects.context_of("a"), Some(json!({ "projectId": "p" })));
        assert_eq!(projects.context_of("b"), None);
        assert!(!projects.is_ready(), "not ready until the projects started");
        projects.mark_ready();
        assert!(projects.is_ready());
        projects.clear();
        assert_eq!(projects.context_of("a"), None);
        assert!(!projects.is_ready());
    }
}
