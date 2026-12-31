use async_trait::async_trait;
use codebot_app_catalog::agent_text::source_text;
use codebot_app_catalog::import::archive::read_archive;
use codebot_app_services::AgentService;
use codebot_instance_transfer::history::{HistoryImport, import_history};
use codebot_instance_transfer::service::archive_limits;
use codebot_instance_transfer::zip::{ZipEntry, write_zip};
use serde_json::{Map, Value, json};

struct Nothing;

#[async_trait]
impl AgentService for Nothing {}

fn entry(name: &str, text: String) -> ZipEntry {
    ZipEntry { name: name.to_owned(), read: Box::new(move || Ok(text.into_bytes())), executable: None }
}

#[tokio::test]
async fn an_import_tells_about_a_damaged_part_a_message_and_a_missing_file() {
    let folder = tempfile::tempdir().unwrap();
    let zip = folder.path().join("in.zip");
    let index = json!({
        "threads": [{
            "main": true, "title": "", "titleSource": "auto", "origin": "user", "archived": false, "routineKey": null,
            "parts": ["agents/a/history/chat-1-1.json", "agents/a/history/chat-1-2.json"],
        }],
        "files": [{ "id": "f1", "path": "agents/a/history/files/1", "name": "a.txt", "mimeType": "text/plain" }],
    });
    let entries = vec![
        entry("agents/a/history/index.json", index.to_string()),
        entry("agents/a/history/chat-1-1.json", "[{half".into()),
        entry("agents/a/history/chat-1-2.json", json!([{ "no": "message" }]).to_string()),
    ];
    write_zip(&zip, entries, Box::new(|| 1_770_000_000_000)).unwrap();
    let archive = read_archive(&zip, &archive_limits()).unwrap();
    let none: Map<String, Value> = Map::new();
    let input = HistoryImport {
        index: "agents/a/history/index.json",
        agent_id: "new",
        agent_name: "Alpha",
        prefix: "agents/a/",
        agent_ids: &none,
        routine_ids: &none,
        run_ids: &none,
        scratch: folder.path(),
        reader_id: "me",
    };
    let mut warnings = Vec::new();
    import_history(&archive, &Nothing, &input, &mut warnings).await.unwrap();
    let told = |key: &str| source_text(key, &[("name", "Alpha"), ("count", "1")]);
    assert_eq!(warnings, [told("error.import.transferChatPartsSkipped"), told("error.import.transferMessagesSkipped"), told("error.import.transferChatFilesSkipped")]);
}
