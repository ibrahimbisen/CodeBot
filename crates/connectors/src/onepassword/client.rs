use codebot_catalog::password::{OP_CLI_TIMEOUT, OP_MAX_BUFFER, op_environment, run_cli};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpError {
    Connect(String),
    AppUnreachable(String),
    Cli { message: String, forbidden: bool },
    Aborted,
    Other(String),
}

impl OpError {
    pub fn message(&self) -> String {
        match self {
            Self::Connect(message) | Self::AppUnreachable(message) | Self::Other(message) | Self::Cli { message, .. } => message.clone(),
            Self::Aborted => "This operation was aborted".to_owned(),
        }
    }

    pub fn is_connect_error(&self) -> bool {
        matches!(self, Self::Connect(_) | Self::AppUnreachable(_) | Self::Cli { .. })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ItemOverview {
    pub id: String,
    pub title: String,
    pub category: String,
    pub websites: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub fields: Vec<Value>,
    pub websites: Vec<(String, String)>,
}

pub type CliPath = Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>;
pub type ParentEnv = Arc<dyn Fn() -> BTreeMap<String, String> + Send + Sync>;

pub struct OpClient {
    token: String,
    cli: CliPath,
    parent: ParentEnv,
}

const EXACT: &str = "ExactDomain";
const NEVER: &str = "Never";

fn category(value: &str) -> String {
    match value {
        "LOGIN" => "Login".to_owned(),
        other => other.to_owned(),
    }
}

fn fill_rule(url: &Value) -> &'static str {
    match url.get("autofill").and_then(Value::as_str) {
        Some(rule) if rule.eq_ignore_ascii_case("never") => NEVER,
        _ => EXACT,
    }
}

fn websites(value: &Value) -> Vec<(String, String)> {
    value
        .get("urls")
        .and_then(Value::as_array)
        .map(|urls| urls.iter().filter_map(|url| url.get("href").and_then(Value::as_str).map(|href| (href.to_owned(), fill_rule(url).to_owned()))).collect())
        .unwrap_or_default()
}

fn field_type(value: &str) -> &str {
    match value {
        "OTP" => "Totp",
        "CONCEALED" => "Concealed",
        "STRING" => "Text",
        "EMAIL" => "Email",
        "URL" => "Url",
        "PHONE" => "Phone",
        "DATE" => "Date",
        "MONTH_YEAR" => "MonthYear",
        other => other,
    }
}

fn sdk_field(field: &Value) -> Value {
    let kind = field.get("type").and_then(Value::as_str).unwrap_or_default();
    let mut out = serde_json::Map::new();
    out.insert("id".into(), field.get("id").cloned().unwrap_or(Value::String(String::new())));
    out.insert("fieldType".into(), Value::String(field_type(kind).to_owned()));
    out.insert("value".into(), field.get("value").cloned().unwrap_or(Value::String(String::new())));
    if kind == "OTP" {
        let code = field.get("totp").cloned().unwrap_or(Value::Null);
        out.insert("details".into(), serde_json::json!({ "type": "Otp", "content": { "code": code } }));
    }
    Value::Object(out)
}

fn unexpected() -> OpError {
    OpError::Other("The 1Password CLI answered in an unexpected form.".to_owned())
}

impl OpClient {
    pub fn new(token: String, cli: CliPath, parent: ParentEnv) -> Self {
        Self { token, cli, parent }
    }

    async fn call(&self, args: &[&str]) -> Result<Value, OpError> {
        let Some(executable) = (self.cli)() else {
            return Err(OpError::Connect(crate::text::text("error.connector.onePasswordCliMissing")));
        };
        let mut env = op_environment(&(self.parent)());
        env.insert("OP_SERVICE_ACCOUNT_TOKEN".to_owned(), self.token.clone());
        let arguments: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let output = run_cli(&executable, &arguments, &env, OP_CLI_TIMEOUT, OP_MAX_BUFFER, &CancellationToken::new())
            .await
            .map_err(|error| OpError::Other(format!("{error:?}")))?;
        if output.code != Some(0) || output.killed {
            let trimmed = codebot_catalog::skills::js_trim(&output.stderr);
            let detail = trimmed.split('\n').next_back().unwrap_or_default();
            let detail = if detail.is_empty() { format!("Command failed: {} {}", executable.display(), arguments.join(" ")) } else { detail.to_owned() };
            return Err(OpError::Other(detail));
        }
        serde_json::from_str(&output.stdout).map_err(|_| unexpected())
    }

    pub async fn vaults(&self) -> Result<Vec<(String, String)>, OpError> {
        let value = self.call(&["vault", "list", "--format", "json"]).await?;
        let list = value.as_array().ok_or_else(unexpected)?;
        list.iter()
            .map(|vault| {
                let id = vault.get("id").and_then(Value::as_str).ok_or_else(unexpected)?;
                let name = vault.get("name").and_then(Value::as_str).ok_or_else(unexpected)?;
                Ok((id.to_owned(), name.to_owned()))
            })
            .collect()
    }

    pub async fn items(&self, vault_id: &str) -> Result<Vec<ItemOverview>, OpError> {
        let value = self.call(&["item", "list", "--vault", vault_id, "--format", "json"]).await?;
        let list = value.as_array().ok_or_else(unexpected)?;
        list.iter()
            .map(|item| {
                let id = item.get("id").and_then(Value::as_str).ok_or_else(unexpected)?;
                Ok(ItemOverview {
                    id: id.to_owned(),
                    title: item.get("title").and_then(Value::as_str).unwrap_or_default().to_owned(),
                    category: category(item.get("category").and_then(Value::as_str).unwrap_or_default()),
                    websites: websites(item),
                })
            })
            .collect()
    }

    pub async fn item(&self, vault_id: &str, item_id: &str) -> Result<Item, OpError> {
        let value = self.call(&["item", "get", item_id, "--vault", vault_id, "--format", "json"]).await?;
        let fields = value.get("fields").and_then(Value::as_array).map(|fields| fields.iter().map(sdk_field).collect()).unwrap_or_default();
        Ok(Item { fields, websites: websites(&value) })
    }
}

#[cfg(test)]
mod tests {
    use super::websites;

    fn fills(url: serde_json::Value, origin: &str) -> bool {
        super::super::saved_for(&websites(&serde_json::json!({ "urls": [url] })), origin)
    }

    #[test]
    fn a_login_is_for_the_saved_host_only() {
        let saved = serde_json::json!({ "href": "https://login.example.com/start", "primary": true });
        assert!(fills(saved.clone(), "https://login.example.com"));
        assert!(!fills(saved.clone(), "https://pages.example.com"));
        assert!(!fills(saved, "https://example.com"));
    }

    #[test]
    fn the_www_address_of_a_saved_host_is_the_same_website() {
        let bare = serde_json::json!({ "href": "https://example.com", "primary": true });
        let www = serde_json::json!({ "href": "https://www.example.com/start", "primary": true });
        assert!(fills(bare.clone(), "https://www.example.com"));
        assert!(fills(www.clone(), "https://example.com"));
        for origin in ["https://login.example.com", "https://www.login.example.com", "http://www.example.com", "https://www.example.com:8443"] {
            assert!(!fills(bare.clone(), origin) && !fills(www.clone(), origin), "{origin}");
        }
        assert!(!fills(serde_json::json!({ "href": "https://github.io" }), "https://www.github.io"));
    }

    #[test]
    fn a_website_that_must_not_be_filled_is_left_out() {
        assert!(!fills(serde_json::json!({ "href": "https://example.com", "autofill": "never" }), "https://example.com"));
    }
}
