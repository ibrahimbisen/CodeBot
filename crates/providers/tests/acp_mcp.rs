//! `acp_mcp_servers` against the TypeScript `acpMcpServers` (`tests/ts/record-acp-mcp.ts`).
use codebot_providers::acp_mcp::{McpForm, acp_mcp_servers_with};
use serde_json::{Value, json};

#[test]
fn mcp_handoff_matches_the_ts_code() {
    // The recorder sets this variable to prove passthrough.
    let lookup = |name: &str| (name == "CASE_PASS_A").then(|| "from-env".to_string());
    let cases: Vec<Value> = serde_json::from_str(include_str!("fixtures/acp-mcp.cases.json")).unwrap();
    assert!(cases.len() >= 19);
    for case in cases {
        let servers = case["servers"].as_array().unwrap();
        let own: Vec<String> = case["own"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
        let options = McpForm {
            grok_names: case["grok"].as_bool().unwrap(),
            relays_stdio: case["relaysStdio"].as_bool().unwrap(),
            limit: case["limit"].as_u64().map(|n| n as usize),
        };
        let got = acp_mcp_servers_with(servers, &own, &options, &lookup);
        assert_eq!(json!({"servers": got.servers, "dropped": got.dropped}), case["result"], "{}", case["name"]);
        for (given, saved) in &got.names {
            assert!(got.servers.iter().any(|server| server["name"] == json!(given)), "{given}");
            assert!(servers.iter().any(|server| server["config"]["name"] == json!(saved)), "{saved}");
        }
        assert_eq!(got.names.len(), got.servers.len(), "{}", case["name"]);
    }
}
