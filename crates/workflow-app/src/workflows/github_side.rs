//! The GitHub side of the workflows over the app's one GitHub connection (the connector of Settings and of the agents'
//! GitHub tools): `workflowGitHubDirectory` and `createGitHubRest` of src/main/github-rest.ts, and `watchGitHub`.
use std::sync::Arc;

use async_trait::async_trait;
use codebot_connectors::github::GitHubConnector;
use codebot_connectors::github::rest::{GitHubRest, RestFailure};
use serde_json::Value;

use super::engine::GitHubFailure;
use super::service::WorkflowGitHub;
use super::store::store_error;
use super::text::{text, text_with};
use crate::fail::{Failure, Outcome};

/// Takes the repositories that the triggers of the running workflows watch (`githubRelay.setRepositories`).
pub type Watch = Arc<dyn Fn(Vec<String>) + Send + Sync>;

pub struct ConnectorGitHub {
    connector: Arc<GitHubConnector>,
    rest: GitHubRest,
    watch: Watch,
}

impl ConnectorGitHub {
    pub fn new(connector: Arc<GitHubConnector>, watch: Watch) -> Self {
        let rest = connector.workflow_rest();
        Self { connector, rest, watch }
    }

    /// Tests: the same account with a client of another server.
    pub fn with_rest(connector: Arc<GitHubConnector>, rest: GitHubRest, watch: Watch) -> Self {
        Self { connector, rest, watch }
    }
}

/// The text of a failed GitHub call (`httpFailure` of github-rest.ts).
pub fn rest_failure(failure: RestFailure) -> GitHubFailure {
    let message = match failure.code {
        "notConnected" => text("error.workflow.githubNotConnected"),
        "noWrite" => text("error.workflow.githubNoWrite"),
        "locked" => text("error.workflow.githubLocked"),
        "noAccess" => text("error.workflow.githubNoAccess"),
        "invalid" => text_with("error.workflow.githubRefused", &[("detail", &failure.detail)]),
        _ => text("error.workflow.githubUnreachable"),
    };
    GitHubFailure { code: failure.code.to_owned(), message }
}

#[async_trait]
impl WorkflowGitHub for ConnectorGitHub {
    async fn catalog(&self) -> Outcome<Value> {
        self.connector.workflow_catalog().await.map_err(|error| Failure::text(error.message()))
    }

    async fn options(&self, repository: &str) -> Outcome<Value> {
        self.rest.options(repository).await.map_err(|failure| store_error("refused", rest_failure(failure).message))
    }

    fn watch(&self, repositories: Vec<String>) {
        (self.watch)(repositories);
    }

    fn api(&self) -> bool {
        true
    }

    fn app_slug(&self) -> Option<String> {
        self.connector.app_slug()
    }

    async fn attach_files(&self, change: Value) -> Value {
        self.rest.attach_files(change).await
    }

    async fn change(&self, change: Value) -> Result<Value, GitHubFailure> {
        self.rest.change(&change).await.map_err(rest_failure)
    }

    async fn recent_events(&self, repository: &str, event: &str) -> Result<Vec<Value>, GitHubFailure> {
        self.rest.recent_events(repository, event).await.map_err(rest_failure)
    }
}
