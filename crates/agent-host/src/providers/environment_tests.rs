//! The variables of the app (the sign-in of the GitHub connection) that a new process of an agent gets.

use super::{AgentGitConfig, EnvironmentSource, ProviderContext, claude_client, muse_client, pi_client};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct App {
    github: Arc<Mutex<bool>>,
    asked: Arc<Mutex<Vec<AgentGitConfig>>>,
}

fn variables(connected: bool) -> Vec<(String, String)> {
    if connected { vec![("GH_CONFIG_DIR".into(), "/data/gh".into())] } else { Vec::new() }
}

impl ProviderContext for App {
    fn agent_environment(&self) -> Vec<(String, String)> {
        variables(*self.github.lock().unwrap())
    }
    fn agent_environment_reader(&self, git: AgentGitConfig) -> EnvironmentSource {
        self.asked.lock().unwrap().push(git);
        let github = Arc::clone(&self.github);
        Arc::new(move || variables(*github.lock().unwrap()))
    }
}

fn signed_in(environment: &EnvironmentSource) -> bool {
    environment().contains(&("GH_CONFIG_DIR".to_owned(), "/data/gh".to_owned()))
}

fn follows_the_connection(
    name: &str,
    git: AgentGitConfig,
    source: impl Fn(&dyn ProviderContext) -> EnvironmentSource,
) {
    let app = App::default();
    let environment = source(&app);
    assert!(!signed_in(&environment), "{name}");
    *app.github.lock().unwrap() = true;
    assert!(signed_in(&environment), "{name}: a new process does not get the connection");
    *app.github.lock().unwrap() = false;
    assert!(!signed_in(&environment), "{name}: a new process keeps the connection");
    assert_eq!(*app.asked.lock().unwrap(), [git], "{name}");
}

#[test]
fn a_new_claude_process_follows_the_github_connection() {
    follows_the_connection("claude", AgentGitConfig::Count, claude_client::environment);
}

#[test]
fn a_new_pi_process_follows_the_github_connection() {
    follows_the_connection("deepseek", AgentGitConfig::Parameters, |context| {
        pi_client::environment("deepseek", context)
    });
}

#[test]
fn a_new_muse_process_follows_the_github_connection() {
    follows_the_connection("muse", AgentGitConfig::Parameters, muse_client::environment);
}
