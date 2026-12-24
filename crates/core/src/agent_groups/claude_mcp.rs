use codebot_app_services::AppServices;
use codebot_claude::user_mcp::{self, Locations, UserMcpChoice, UserMcpServer};
use codebot_host_admin::store::{Kind, Store};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

pub const SWITCHES_FILE: &str = "codebot-claude-mcp-v1.json";

static SWITCHES: Kind = Kind {
    file: SWITCHES_FILE,
    default: || json!({ "servers": {} }),
    decode: |parsed| {
        let servers = parsed.get("servers")?.as_object()?;
        let kept: Map<String, Value> =
            servers.iter().filter(|(_, on)| on.is_boolean()).map(|(key, on)| (key.clone(), on.clone())).collect();
        Some(json!({ "servers": kept }))
    },
};

pub struct ClaudeMcp {
    services: AppServices,
    switches: Store,
}

fn locations() -> Locations {
    let home = std::env::home_dir().unwrap_or_default();
    let variable = std::env::var("CLAUDE_CONFIG_DIR").ok();
    Locations::new(&home, variable.as_deref())
}

fn server_names(configs: &[Value]) -> Vec<String> {
    configs.iter().filter_map(|config| config["name"].as_str()).map(str::to_string).collect()
}

fn payload_text(params: &Value, key: &str) -> Result<String, String> {
    params["payload"][key]
        .as_str()
        .filter(|text| !text.is_empty() && text.len() <= 8_192)
        .map(str::to_string)
        .ok_or_else(|| format!("{key} is required."))
}

impl ClaudeMcp {
    pub fn new(services: AppServices, user_data: &Path) -> Self {
        Self { services, switches: Store::new(&SWITCHES, user_data) }
    }

    async fn read_switches(self: &Arc<Self>) -> HashMap<String, bool> {
        let me = Arc::clone(self);
        let value = tokio::task::spawn_blocking(move || me.switches.get()).await.ok().and_then(Result::ok);
        value
            .and_then(|value| value.get("servers").and_then(Value::as_object).cloned())
            .map(|servers| servers.into_iter().filter_map(|(key, on)| on.as_bool().map(|on| (key, on))).collect())
            .unwrap_or_default()
    }

    async fn app_servers(&self) -> Vec<Value> {
        self.services.agents().list_mcp_servers().await.unwrap_or_default()
    }

    pub async fn choice(self: &Arc<Self>) -> UserMcpChoice {
        UserMcpChoice {
            switches: self.read_switches().await,
            app_names: server_names(&self.app_servers().await),
            locations: Some(locations()),
        }
    }

    async fn found() -> Vec<UserMcpServer> {
        tokio::task::spawn_blocking(|| user_mcp::all(&locations())).await.unwrap_or_default()
    }

    pub async fn list(self: &Arc<Self>) -> Value {
        let servers = Self::found().await;
        let choice = self.choice().await;
        let shadowed = user_mcp::shadowed_by_scope(&servers);
        Value::Array(servers.iter().map(|server| user_mcp::summary(server, &choice, &shadowed)).collect())
    }

    pub async fn set_enabled(self: &Arc<Self>, params: &Value) -> Result<Value, String> {
        let key = payload_text(params, "key")?;
        let enabled = params["payload"]["enabled"].as_bool().ok_or("enabled is required.")?;
        let me = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            me.switches.update(|mut value| {
                if !value.get("servers").is_some_and(Value::is_object) {
                    value = json!({ "servers": {} });
                }
                value["servers"][key] = Value::Bool(enabled);
                value
            })
        })
        .await
        .map_err(|error| error.to_string())?
        .map_err(|failure| failure.to_string())?;
        Ok(self.list().await)
    }

    pub async fn import(self: &Arc<Self>, params: &Value) -> Result<Value, String> {
        let key = payload_text(params, "key")?;
        payload_text(params, "id")?;
        self.import_from(&Self::found().await, &key).await
    }

    async fn import_from(&self, servers: &[UserMcpServer], key: &str) -> Result<Value, String> {
        let server = servers.iter().find(|server| server.key == key).ok_or("This Claude Code MCP server is gone.")?;
        if server_names(&self.app_servers().await).iter().any(|name| name.eq_ignore_ascii_case(&server.name)) {
            return Err(format!("The app already has an MCP server named {}.", server.name));
        }
        let config = user_mcp::app_config(server, "")
            .ok_or("The app cannot connect to this type of MCP server. Add it by hand.")?;
        let saved = self.services.agents().save_mcp_server(json!({ "config": config })).await.map_err(|error| error.to_string())?;
        Ok(Value::Array(saved))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use codebot_app_services::{AgentService, ServiceError};
    use codebot_claude::user_mcp::Scope;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Saved(Mutex<Vec<Value>>);

    #[async_trait]
    impl AgentService for Saved {
        async fn list_mcp_servers(&self) -> Result<Vec<Value>, ServiceError> {
            Ok(vec![json!({ "id": "mcp-1", "name": "Existing" })])
        }
        async fn save_mcp_server(&self, input: Value) -> Result<Vec<Value>, ServiceError> {
            if input["config"]["id"].as_str() != Some("") {
                return Err(ServiceError::new("This MCP server no longer exists."));
            }
            self.0.lock().unwrap().push(input);
            Ok(vec![json!({ "id": "mcp-2" })])
        }
    }

    fn server(name: &str, scope: Scope, config: Value) -> UserMcpServer {
        let Value::Object(config) = config else { panic!("an object") };
        UserMcpServer {
            key: format!("{}:{name}", scope.as_str()),
            name: name.into(),
            scope,
            project: (scope == Scope::Local).then(|| "/work".to_string()),
            plugin: None,
            config,
            approved: true,
        }
    }

    #[tokio::test]
    async fn an_import_adds_a_new_server_of_the_user_and_the_local_scope() {
        let folder = tempfile::tempdir().unwrap();
        let services = AppServices::default();
        let saved = Arc::new(Saved::default());
        services.install_agents(saved.clone());
        let claude = Arc::new(ClaudeMcp::new(services, folder.path()));
        let servers = vec![
            server("fusion", Scope::User, json!({ "type": "http", "url": "http://127.0.0.1:27182/mcp" })),
            server("magic", Scope::Local, json!({ "command": "npx", "args": ["magic"], "env": { "KEY": "k1" } })),
            server("existing", Scope::User, json!({ "command": "x" })),
        ];
        assert_eq!(claude.import_from(&servers, "user:fusion").await, Ok(json!([{ "id": "mcp-2" }])));
        claude.import_from(&servers, "local:magic").await.unwrap();
        let saved = saved.0.lock().unwrap().clone();
        assert_eq!(saved[0]["config"]["url"], json!("http://127.0.0.1:27182/mcp"));
        assert_eq!(saved[1]["config"]["env"], json!([{ "key": "KEY", "value": "k1" }]));
        assert_eq!(saved[1]["config"]["workingDirectory"], json!("/work"));
        assert!(claude.import_from(&servers, "user:existing").await.unwrap_err().contains("already has"));
        assert!(claude.import_from(&servers, "user:gone").await.is_err());
    }
}
