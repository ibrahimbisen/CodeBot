//! The payload decoders of the voice channels (`src/main/ipc/voice-inputs.ts`, `agent-inputs.ts`), with the same
//! error texts.
use crate::bytes;
use crate::contract::{self, SpeechSettings, VoiceServerRoutes, VoiceSettings};
use crate::error::{VoiceError, VoiceResult};
use crate::js;
use serde_json::{Map, Value};

fn record(input: &Value) -> Option<&Map<String, Value>> {
    input.as_object()
}

fn fail<T>(message: &str) -> VoiceResult<T> {
    Err(VoiceError::new(message))
}

/// `parseVoiceTranscription(input)`: a 16 kHz mono 16-bit PCM WAV.
pub fn voice_transcription(input: &Value) -> VoiceResult<Vec<u8>> {
    let Some(audio) = record(input).and_then(|record| bytes::decode(record.get("audio"))) else {
        return fail("Voice audio is required.");
    };
    checked_wav(audio)
}

pub fn checked_wav(audio: Vec<u8>) -> VoiceResult<Vec<u8>> {
    if audio.len() < 44 || audio.len() > contract::MAXIMUM_WAV_BYTES {
        return fail("Voice audio has an invalid length.");
    }
    let u16_at = |at: usize| u16::from_le_bytes([audio[at], audio[at + 1]]);
    let u32_at = |at: usize| u32::from_le_bytes([audio[at], audio[at + 1], audio[at + 2], audio[at + 3]]);
    let valid = &audio[0..4] == b"RIFF"
        && &audio[8..12] == b"WAVE"
        && &audio[12..16] == b"fmt "
        && u32_at(16) == 16
        && u16_at(20) == 1
        && u16_at(22) == 1
        && u32_at(24) == contract::SAMPLE_RATE
        && u16_at(34) == 16
        && &audio[36..40] == b"data"
        && u32_at(40) as usize == audio.len() - 44;
    if !valid {
        return fail("Voice audio must be a 16 kHz mono PCM WAV file.");
    }
    Ok(audio)
}

const EBML_MAGIC: [u8; 4] = [0x1a, 0x45, 0xdf, 0xa3];

/// `parseVoiceRecording(input)`: a WebM recording.
pub fn voice_recording(input: &Value) -> VoiceResult<Vec<u8>> {
    let Some(audio) = record(input).and_then(|record| bytes::decode(record.get("audio"))) else {
        return fail("Voice audio is required.");
    };
    if audio.len() <= EBML_MAGIC.len() || audio.len() > contract::MAXIMUM_RECORDING_BYTES {
        return fail("Voice audio has an invalid length.");
    }
    if audio[..4] != EBML_MAGIC {
        return fail("Voice audio must be a WebM file.");
    }
    Ok(audio)
}

/// `parseVoiceModelRequest(input)`.
pub fn voice_model_request(input: &Value) -> VoiceResult<String> {
    match record(input).map(|record| record.get("modelId")) {
        Some(id) if contract::is_voice_model_id(id) => Ok(js::string(id).unwrap_or_default().to_owned()),
        _ => fail("A known voice model is required."),
    }
}

/// `parseVoiceSettings(input)`.
pub fn voice_settings(input: &Value) -> VoiceResult<VoiceSettings> {
    let Some(record) = record(input) else { return fail("Voice settings need a known model and language.") };
    if !contract::is_voice_model_id(record.get("modelId")) || !contract::is_voice_language(record.get("language")) {
        return fail("Voice settings need a known model and language.");
    }
    Ok(VoiceSettings {
        model_id: js::string(record.get("modelId")).unwrap_or_default().to_owned(),
        language: js::string(record.get("language")).unwrap_or_default().to_owned(),
    })
}

fn api_key(value: Option<&Value>) -> VoiceResult<Option<String>> {
    let text = match value {
        Some(Value::Null) => return Ok(None),
        Some(Value::String(text)) if !js::trim(text).is_empty() => text,
        _ => return Err(VoiceError::text("error.provider.keyRequired")),
    };
    if js::length(text) > contract::VOICE_API_KEY_MAX_LENGTH {
        return Err(VoiceError::text("error.provider.keyTooLong"));
    }
    let key = js::trim(text);
    if !printable_ascii(key) {
        return Err(VoiceError::text("error.provider.keyInvalidCharacters"));
    }
    Ok(Some(key.to_owned()))
}

fn printable_ascii(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

/// `parseVoiceApiKey(input)`: a dictation provider and a key or null.
pub fn voice_api_key(input: &Value) -> VoiceResult<(String, Option<String>)> {
    let provider = record(input).and_then(|record| js::string(record.get("provider")));
    match provider {
        Some(provider) if contract::DICTATION_KEY_PROVIDERS.contains(&provider) => {
            Ok((provider.to_owned(), api_key(record(input).and_then(|record| record.get("key")))?))
        }
        _ => fail("A dictation provider is required."),
    }
}

/// `parseSpeechApiKey(input)`.
pub fn speech_api_key(input: &Value) -> VoiceResult<(String, Option<String>)> {
    let provider = record(input).and_then(|record| js::string(record.get("provider")));
    match provider {
        Some(provider) if contract::SPEECH_KEY_PROVIDERS.contains(&provider) => {
            Ok((provider.to_owned(), api_key(record(input).and_then(|record| record.get("key")))?))
        }
        _ => fail("A speech provider is required."),
    }
}

/// `parseVoiceStream(input)`: the stream id.
pub fn voice_stream(input: &Value) -> VoiceResult<String> {
    match record(input).and_then(|record| js::string(record.get("streamId"))) {
        Some(id) if !id.is_empty() && js::length(id) <= 64 => Ok(id.to_owned()),
        _ => fail("A voice stream is required."),
    }
}

/// `parseVoiceStreamAudio(input)`: the stream id and the PCM chunk.
pub fn voice_stream_audio(input: &Value) -> VoiceResult<(String, Vec<u8>)> {
    let stream = voice_stream(input)?;
    let Some(pcm) = record(input).and_then(|record| bytes::decode(record.get("pcm"))) else {
        return fail("Voice audio is required.");
    };
    if pcm.len() % 2 != 0 || pcm.len() > contract::MAXIMUM_STREAM_CHUNK_BYTES {
        return fail("Voice audio has an invalid length.");
    }
    Ok((stream, pcm))
}

/// `parseSpeechSettings(input)`.
pub fn speech_settings(input: &Value) -> VoiceResult<SpeechSettings> {
    const MESSAGE: &str = "Speech settings need a known model, voice, speed and pause.";
    let Some(record) = record(input) else { return fail(MESSAGE) };
    let live_voice = record.get("codexLiveVoice");
    let valid = record.get("readReplies").is_some_and(Value::is_boolean)
        && contract::is_speech_model_id(record.get("modelId"))
        && contract::is_speech_voice(record.get("voice"))
        && contract::is_eleven_labs_voice(record.get("elevenLabsVoice"))
        && contract::is_xai_voice(record.get("xaiVoice"))
        && contract::is_speech_speed(record.get("speed"))
        && record.get("codexLive").is_some_and(Value::is_boolean)
        && (live_voice == Some(&Value::Null) || contract::is_codex_live_voice(live_voice))
        && contract::is_voice_turn_pause(record.get("turnPauseMs"));
    if !valid {
        return fail(MESSAGE);
    }
    let text = |key: &str| js::string(record.get(key)).unwrap_or_default().to_owned();
    Ok(SpeechSettings {
        read_replies: record.get("readReplies").and_then(Value::as_bool).unwrap_or_default(),
        model_id: text("modelId"),
        voice: text("voice"),
        eleven_labs_voice: text("elevenLabsVoice"),
        xai_voice: text("xaiVoice"),
        speed: record.get("speed").and_then(Value::as_f64).unwrap_or(1.0),
        codex_live: record.get("codexLive").and_then(Value::as_bool).unwrap_or_default(),
        codex_live_voice: js::string(live_voice).map(str::to_owned),
        turn_pause_ms: record.get("turnPauseMs").and_then(Value::as_f64).unwrap_or(1_500.0),
    })
}

/// `requireString(value, field, maxLength)`.
fn require_string<'a>(value: Option<&'a Value>, field: &str, max_length: usize) -> VoiceResult<&'a str> {
    match value {
        Some(Value::String(text)) if !js::trim(text).is_empty() => {
            if js::length(text) > max_length {
                return Err(VoiceError::new(format!("{field} is too long.")));
            }
            Ok(text)
        }
        _ => Err(VoiceError::new(format!("{field} is required."))),
    }
}

/// `agentRequest(decode)`: the server id and the decoded payload.
pub fn agent_request<T>(input: &Value, decode: impl FnOnce(&Value) -> VoiceResult<T>) -> VoiceResult<(String, T)> {
    let Some(record) = record(input) else { return fail("Invalid agent request.") };
    let server_id = require_string(record.get("serverId"), "serverId", contract::IDENTIFIER_LIMIT)?.to_owned();
    let payload = decode(record.get("payload").unwrap_or(&Value::Null))?;
    Ok((server_id, payload))
}

/// `parseVoiceLiveStart(input)`: the agent id and the SDP offer.
pub fn voice_live_start(input: &Value) -> VoiceResult<(String, String)> {
    let record = record(input);
    let agent = record.and_then(|record| js::string(record.get("agentId"))).filter(|id| !id.is_empty());
    let sdp = record.and_then(|record| js::string(record.get("sdp"))).filter(|sdp| !sdp.is_empty());
    let (Some(agent), Some(sdp)) = (agent, sdp) else { return fail("Live voice needs an agent and an offer.") };
    if js::length(sdp) > contract::MAXIMUM_SDP_LENGTH {
        return fail("The live voice offer is too long.");
    }
    Ok((agent.to_owned(), sdp.to_owned()))
}

/// `parseVoiceLiveStop(input)`: the session id.
pub fn voice_live_stop(input: &Value) -> VoiceResult<String> {
    match record(input).and_then(|record| js::string(record.get("sessionId"))) {
        Some(id) if !id.is_empty() => Ok(id.to_owned()),
        _ => fail("Live voice needs a session."),
    }
}

/// `parseSpeechInput(input)`: the text and the language or null.
pub fn speech_input(input: &Value) -> VoiceResult<(String, Option<String>)> {
    const MESSAGE: &str = "Speech needs text and a known language.";
    let Some(record) = record(input) else { return fail(MESSAGE) };
    let text = match record.get("text") {
        Some(Value::String(text)) if !js::trim(text).is_empty() => text,
        _ => return fail(MESSAGE),
    };
    let language = record.get("language");
    if !(language == Some(&Value::Null) || contract::is_speech_language(language)) {
        return fail(MESSAGE);
    }
    if js::length(text) > contract::MAXIMUM_SPEECH_TEXT_LENGTH {
        return fail("The speech text is too long.");
    }
    Ok((text.clone(), js::string(language).map(str::to_owned)))
}

/// `parseBaseUrl(value)` (custom-provider-inputs.ts).
pub fn base_url(value: Option<&Value>) -> VoiceResult<String> {
    let text = require_string(value, "Base URL", contract::BASE_URL_LIMIT)?;
    let url = url::Url::parse(text).map_err(|_| VoiceError::text("error.provider.baseUrlInvalid"))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(VoiceError::text("error.provider.baseUrlProtocol"));
    }
    if !url.username().is_empty() || url.password().is_some_and(|password| !password.is_empty()) {
        return Err(VoiceError::text("error.provider.baseUrlCredentials"));
    }
    Ok(text.to_owned())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConnection {
    pub address: String,
    pub api_key: Option<String>,
    pub server_id: Option<String>,
}

pub fn is_server_id(id: &str) -> bool {
    !id.is_empty() && id != "local" && js::length(id) <= contract::IDENTIFIER_LIMIT
}

/// `parseVoiceServerConnection(input)`.
pub fn voice_server_connection(input: &Value) -> VoiceResult<ServerConnection> {
    let Some(record) = record(input) else { return fail("A voice server is required.") };
    if let Some(server_id) = record.get("serverId").filter(|value| !value.is_null()) {
        let server_id = js::string(Some(server_id)).filter(|id| is_server_id(id));
        let Some(server_id) = server_id else { return fail("A voice server needs a valid computer.") };
        return Ok(ServerConnection { address: String::new(), api_key: None, server_id: Some(server_id.to_owned()) });
    }
    let address = base_url(record.get("address"))?;
    let api_key = match record.get("apiKey") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(js::trim(text)).filter(|key| !key.is_empty()).map(str::to_owned),
        Some(_) => return fail("The API key is not text."),
    };
    if let Some(key) = &api_key {
        if js::length(key) > contract::server_limits::API_KEY {
            return Err(VoiceError::text("error.provider.apiKeyTooLong"));
        }
        if !printable_ascii(key) {
            return Err(VoiceError::text("error.provider.keyInvalidCharacters"));
        }
    }
    Ok(ServerConnection { address, api_key, server_id: None })
}

/// `parseVoiceServerSave(input)`: the server to save, or `None` to remove it.
pub fn voice_server_save(input: &Value) -> VoiceResult<Option<(ServerConnection, VoiceServerRoutes)>> {
    let Some(record) = record(input) else { return fail("A voice server is required.") };
    if record.get("server") == Some(&Value::Null) {
        return Ok(None);
    }
    let server = record.get("server").filter(|server| server.is_object());
    let Some(routes) = server.and_then(|server| contract::voice_server_routes(server.get("routes"))) else {
        return fail("A voice server needs valid routes.");
    };
    let connection = voice_server_connection(server.unwrap_or(&Value::Null))?;
    Ok(Some((connection, routes)))
}
