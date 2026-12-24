use std::path::Path;

use codebot_app_catalog::agent_text::text;

const FAMILIES: [&str; 3] = ["dialog.", "error.", "status."];

#[test]
fn every_text_of_a_transfer_has_words() {
    let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut keys = 0;
    for file in std::fs::read_dir(sources).unwrap() {
        let path = file.unwrap().path();
        let source = std::fs::read_to_string(&path).unwrap();
        for key in source.split('"').filter(|part| FAMILIES.iter().any(|family| part.starts_with(family))) {
            keys += 1;
            let known = [text(key), codebot_agent_host::texts::text(key), codebot_workflow_app::workflows::text::text(key)];
            let used = match key {
                "status.agent.importedChatTitle" => &known[1],
                "error.workflow.newerSteps" => &known[2],
                _ => &known[0],
            };
            assert_ne!(used, key, "{} shows the key {key}", path.display());
        }
    }
    assert!(keys > 50, "{keys}");
}
