use codebot_agent_host::host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use codebot_runtime::host_ports::HostCall;
use serde_json::{Value, json};
use std::sync::Arc;

async fn port(host: &Arc<AgentHost>, name: &str, args: Value) -> Result<Value, String> {
    let args = args.as_array().unwrap().clone();
    let call = HostCall { scope: "tools", ctx: None, name: name.into(), args };
    host.run(move |host| async move { host.ports().handle_async(&call).await }).await.expect("the agent thread runs")
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_make_read_and_delete_shared_tables() {
    let folder = tempfile::tempdir().unwrap();
    let host = AgentHost::new(AgentHostConfig {
        user_data: folder.path().join("data"),
        home: folder.path().join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services: AppServices::not_ready(),
    });
    let made = port(&host, "tables.execute", json!(["ada", "CREATE TABLE plants (name TEXT)", []])).await.unwrap();
    assert_eq!(made["ok"], true, "{made}");
    let filled = port(&host, "tables.execute", json!(["bo", "INSERT INTO plants VALUES (?)", ["fern"]])).await.unwrap();
    assert_eq!(filled["value"]["changes"], 1, "{filled}");
    let read = port(&host, "tables.query", json!(["SELECT name FROM plants", []])).await.unwrap();
    assert_eq!(read["value"], json!({ "columns": ["name"], "rows": [["fern"]], "truncated": false }));
    let refused = port(&host, "tables.query", json!(["DELETE FROM plants", []])).await.unwrap();
    assert_eq!(refused["message"], "Use execute_data for DELETE. query_data only reads.");
    let listed = port(&host, "tables.list", json!([])).await.unwrap();
    assert_eq!(listed["value"][0]["ownerAgentId"], "ada", "{listed}");
    assert_eq!(port(&host, "tables.remove", json!(["bo", "plants"])).await.unwrap()["ok"], false);
    assert_eq!(port(&host, "tables.remove", json!(["ada", "plants"])).await.unwrap()["value"], "plants");
}
