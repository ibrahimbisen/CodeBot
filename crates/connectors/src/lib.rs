pub mod agent_environment;
pub mod bitwarden;
pub mod cipher;
pub mod effects;
pub mod error;
pub mod events;
pub mod files;
pub mod github;
pub mod installer;
pub mod ipc;
pub mod onepassword;
pub mod password_managers;
pub mod record_store;
pub mod redact;
pub mod remote;
pub mod serde_js;
pub mod text;
pub mod vault;

use bitwarden::Bitwarden;
use cipher::SecretCipher;
use codebot_services::bw_host::HostParts;
use codebot_services::secret_cipher::{AppCipher, StorageParams};
use effects::{EffectSlot, Effects};
use events::Events;
use github::{GitHubConnector, GitHubParts};
use onepassword::{OnePassword, OnePasswordOptions, OnePasswordParts};
use password_managers::{PasswordManagerParts, PasswordManagers};
use std::path::PathBuf;
use std::sync::Arc;
use vault::service::VaultService;
use vault::store::VaultStore;

pub use ipc::{FOR_ANOTHER_COMPUTER, RENDERER_EVENTS, RENDERER_METHODS, register};

pub const VAULT_FILE: &str = "codebot-vault-v1.json";
pub const GITHUB_CONNECTOR_FILE: &str = "codebot-github-connector-v1.json";
pub const ONEPASSWORD_CONNECTOR_FILE: &str = "codebot-onepassword-connector-v1.json";
pub const BITWARDEN_CONNECTOR_FILE: &str = "codebot-bitwarden-connector-v1.json";
pub const PROTONPASS_CONNECTOR_FILE: &str = "codebot-protonpass-connector-v1.json";

pub struct ConnectorsConfig {
    pub user_data: PathBuf,
    pub cipher: Option<AppCipher>,
    pub storage: Option<StorageParams>,
    pub bitwarden_parts: Option<HostParts>,
    pub password_manager_parts: Option<PasswordManagerParts>,
    pub onepassword_parts: Option<OnePasswordParts>,
    pub github_parts: Option<GitHubParts>,
}

impl ConnectorsConfig {
    pub fn new(user_data: PathBuf) -> Self {
        Self { user_data, cipher: None, storage: None, bitwarden_parts: None, password_manager_parts: None, onepassword_parts: None, github_parts: None }
    }
}

pub struct Connectors {
    user_data: PathBuf,
    events: Arc<Events>,
    effects: Arc<EffectSlot>,
    started: tokio::sync::OnceCell<()>,
    vault: Arc<VaultService>,
    bitwarden: Arc<Bitwarden>,
    password_managers: PasswordManagers,
    onepassword: Arc<OnePassword>,
    github: Arc<GitHubConnector>,
}

impl Connectors {
    pub fn new(config: ConnectorsConfig) -> Arc<Self> {
        Arc::new(Self::build(config))
    }

    pub fn build(config: ConnectorsConfig) -> Self {
        let app_cipher = match config.cipher {
            Some(cipher) => cipher,
            None => {
                cipher::choose_test_keys_in_test_mode();
                AppCipher::open(&config.storage.unwrap_or_else(|| cipher::storage_params(&config.user_data)))
            }
        };
        let shared: Arc<dyn SecretCipher> = Arc::new(app_cipher.clone());
        let events = Arc::new(Events::default());
        let vault = VaultService::new(VaultStore::new(config.user_data.join(VAULT_FILE), Arc::clone(&shared)), Arc::clone(&shared), Arc::clone(&events));
        let bitwarden = Arc::new(Bitwarden::new(&config.user_data, app_cipher.clone(), config.bitwarden_parts, Arc::clone(&events)));
        let parts = config.password_manager_parts.unwrap_or_else(|| PasswordManagerParts::system(&config.user_data));
        let password_managers = PasswordManagers::new(&config.user_data, shared, parts, &events);
        let parts = config.onepassword_parts.unwrap_or_else(|| OnePasswordParts::system(&config.user_data));
        let onepassword = OnePassword::new(
            OnePasswordOptions {
                store_path: config.user_data.join(ONEPASSWORD_CONNECTOR_FILE),
                cipher: Box::new(app_cipher.clone()),
                host_name: parts.host_name,
                installer: parts.installer,
                find_cli: parts.find_cli,
                parent_env: parts.parent_env,
                now: parts.now,
            },
            Arc::clone(&events),
        );
        let effects = Arc::new(EffectSlot::default());
        let parts = config.github_parts.unwrap_or_else(|| GitHubParts::system(codebot_app_services::account::PLACEHOLDER_API_URL.to_owned()));
        let github = GitHubConnector::new(
            config.user_data.join(GITHUB_CONNECTOR_FILE),
            Box::new(app_cipher),
            config.user_data.join("provider-state").join("github"),
            parts,
            Arc::clone(&events),
        );
        let opener = Arc::clone(&effects);
        github.set_open_page(Arc::new(move |url| opener.get().open_link(url)));
        Self { user_data: config.user_data, events, effects, started: tokio::sync::OnceCell::new(), vault, bitwarden, password_managers, onepassword, github }
    }

    pub async fn start(&self) {
        self.started
            .get_or_init(|| async {
                self.events.start();
                self.github.load().await;
                self.vault.load_async().await;
                let bitwarden = Arc::clone(&self.bitwarden);
                let _ = tokio::task::spawn_blocking(move || bitwarden.load()).await;
                self.onepassword.load().await;
                self.password_managers.load().await;
            })
            .await;
    }

    pub async fn stop_bitwarden(&self) {
        let bitwarden = Arc::clone(&self.bitwarden);
        let _ = tokio::task::spawn_blocking(move || bitwarden.dispose()).await;
    }

    pub async fn stop_password_managers(&self) {
        self.password_managers.dispose().await;
    }

    pub async fn stop_onepassword(&self) {
        self.onepassword.dispose().await;
    }

    pub async fn stop_github(&self) {
        self.github.dispose().await;
    }

    pub async fn stop(&self) {
        self.stop_github().await;
        self.stop_onepassword().await;
        self.stop_bitwarden().await;
        self.stop_password_managers().await;
    }

    pub fn user_data(&self) -> &PathBuf {
        &self.user_data
    }

    pub fn events(&self) -> &Arc<Events> {
        &self.events
    }

    pub fn set_effects(&self, effects: Arc<dyn Effects>) {
        self.effects.set(effects);
    }

    pub fn effects(&self) -> Arc<dyn Effects> {
        self.effects.get()
    }

    pub fn vault(&self) -> &Arc<VaultService> {
        &self.vault
    }

    pub fn bitwarden(&self) -> &Arc<Bitwarden> {
        &self.bitwarden
    }

    pub fn password_managers(&self) -> &PasswordManagers {
        &self.password_managers
    }

    pub fn onepassword(&self) -> &Arc<OnePassword> {
        &self.onepassword
    }

    pub fn github(&self) -> &Arc<GitHubConnector> {
        &self.github
    }
}
