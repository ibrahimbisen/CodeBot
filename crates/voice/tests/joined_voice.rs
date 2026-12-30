use async_trait::async_trait;
use codebot_app_services::{AppServices, RemoteServers, ServiceError};
use codebot_voice::events::Events;
use codebot_voice::joined::CAPABILITY;
use codebot_voice::prefs::{ApiKeyStore, VoiceServerPreferenceStore};
use codebot_voice::server::VoiceServerService;
use codebot_voice::{bytes, contract};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

struct Mini {
    state: &'static str,
    served: bool,
    status: Value,
    sent: Mutex<Vec<(String, String, Vec<u8>)>>,
}

impl Mini {
    fn new(state: &'static str, served: bool, status: Value) -> Arc<Self> {
        Arc::new(Self { state, served, status, sent: Mutex::default() })
    }
}

#[async_trait]
impl RemoteServers for Mini {
    async fn list(&self) -> Vec<Value> {
        vec![json!({ "id": "mini", "state": self.state })]
    }

    async fn supports_capability(&self, server_id: &str, capability: &str) -> bool {
        self.served && server_id == "mini" && capability == CAPABILITY
    }

    async fn exchange_bytes(
        &self,
        server_id: &str,
        path: &str,
        _content_type: &'static str,
        body: Vec<u8>,
        _timeout_ms: u64,
    ) -> Result<Vec<u8>, ServiceError> {
        self.sent.lock().unwrap().push((server_id.to_owned(), path.to_owned(), body));
        Ok(match path {
            "/v1/voice-server/status" => self.status.to_string().into_bytes(),
            "/v1/voice-server/speak" => contract::encode_wav(&[1, 0, 2, 0], 24_000),
            _ => json!({ "text": " Hello " }).to_string().into_bytes(),
        })
    }
}

fn service(folder: &std::path::Path, mini: &Arc<Mini>) -> VoiceServerService {
    let preferences = Arc::new(VoiceServerPreferenceStore::new(folder.join("voice-server.json")));
    preferences.load().expect("load the server");
    let cipher = Arc::new(codebot_services::FakeCipher { persist: true });
    let key = Arc::new(ApiKeyStore::new(folder.join("voice-server-key.json"), cipher));
    key.load().expect("load the key");
    let services = AppServices::not_ready();
    services.install_servers(Arc::clone(mini) as Arc<dyn RemoteServers>);
    VoiceServerService::new(preferences, key, Events::new()).with_services(services)
}

fn routes() -> Value {
    json!({ "dictation": true, "speech": true, "transcriptionModel": "whisper", "speechModel": "kokoro", "voice": "af" })
}

#[tokio::test]
async fn the_voice_server_of_another_computer_gets_the_audio_and_the_text() {
    let folder = tempfile::tempdir().expect("a folder");
    let mini = Mini::new("online", true, routes());
    let voice = service(folder.path(), &mini);
    let found = voice.probe(&json!({ "address": "", "apiKey": null, "serverId": "mini" })).await.expect("an answer");
    let models = json!({ "transcription": ["whisper"], "speech": ["kokoro"], "voices": ["af"] });
    assert_eq!(found, json!({ "ok": true, "models": models }));
    let save = json!({ "server": { "address": "", "apiKey": null, "serverId": "mini", "routes": routes() } });
    let saved = voice.set(&save).await.expect("saved");
    assert_eq!(saved, json!({ "address": "", "hasApiKey": false, "routes": routes(), "serverId": "mini" }));

    let again = service(folder.path(), &mini);
    assert_eq!(again.get(), saved, "the choice stays after a restart");
    assert_eq!(again.transcribe(vec![7; 50], "tr").await.expect("a text"), json!({ "text": "Hello" }));
    let spoken = again.speak("Good morning").await.expect("a sound");
    assert_eq!(spoken["sampleRate"], 24_000);
    assert_eq!(bytes::decode(Some(&spoken["pcm"])).expect("bytes").len(), 4);
    let sent = mini.sent.lock().unwrap().clone();
    assert_eq!(sent[1], ("mini".into(), "/v1/voice-server/transcribe?language=tr".into(), vec![7; 50]));
    assert_eq!(sent[2].2, json!({ "text": "Good morning" }).to_string().into_bytes());
}

#[tokio::test]
async fn a_computer_that_cannot_help_says_why() {
    let none = json!({ "dictation": false, "speech": false, "transcriptionModel": null, "speechModel": null, "voice": null });
    for (state, served, status, wanted) in [
        ("offline", true, routes(), "error.voice.server.computerOffline"),
        ("online", false, routes(), "error.voice.server.computerUpdate"),
        ("online", true, none, "error.voice.server.computerNotSetUp"),
    ] {
        let folder = tempfile::tempdir().expect("a folder");
        let voice = service(folder.path(), &Mini::new(state, served, status));
        let answer = voice.probe(&json!({ "serverId": "mini" })).await.expect("an answer");
        assert_eq!(answer, json!({ "ok": false, "field": "address", "message": codebot_voice::text::text(wanted) }));
    }
}

#[tokio::test]
async fn a_computer_shares_only_a_voice_server_with_its_own_address() {
    let folder = tempfile::tempdir().expect("a folder");
    let voice = service(folder.path(), &Mini::new("online", true, routes()));
    assert!(!voice.shared_routes().dictation);
    let own = json!({ "address": "http://studio.local:8000/v1", "apiKey": null, "routes": routes() });
    voice.set(&json!({ "server": own })).await.expect("saved");
    assert_eq!(voice.shared_routes().to_json(), routes());
    let joined = json!({ "address": "", "apiKey": null, "serverId": "mini", "routes": routes() });
    voice.set(&json!({ "server": joined })).await.expect("saved");
    assert!(!voice.shared_routes().dictation && !voice.shared_routes().speech);
}
