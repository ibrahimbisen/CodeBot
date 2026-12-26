//! The transcription host (voice-transcription-host.ts): the recognizer of the selected model, the speech check, and
//! the transcription of a recording in parts.
use super::signal::{self, SAMPLE_RATE};
use super::sherpa::{Api, Detector, OfflineRecognizerConfig, Recognizer, Strings, VadModelConfig};
use super::{Failure, Libraries, MAXIMUM_THREADS, answer, integer, is_session_config, pcm, provider_for, request_id, string};
use serde_json::{Map, Value};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;

const WHISPER_TOKENS_PER_SECOND: &str = "15";
const MAXIMUM_LEADING_SILENCE_SAMPLES: f64 = SAMPLE_RATE as f64;
const SPEECH_WINDOW_SAMPLES: usize = 512;
const SPEECH_BUFFER_SECONDS: f32 = 30.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    NemoTransducer,
    Whisper,
    CohereTranscribe,
}

impl Engine {
    pub fn name(self) -> &'static str {
        match self {
            Engine::NemoTransducer => "nemo-transducer",
            Engine::Whisper => "whisper",
            Engine::CohereTranscribe => "cohere-transcribe",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        match name {
            "nemo-transducer" => Some(Engine::NemoTransducer),
            "whisper" => Some(Engine::Whisper),
            "cohere-transcribe" => Some(Engine::CohereTranscribe),
            _ => None,
        }
    }
}

struct Request {
    library: String,
    model_directory: String,
    engine: Engine,
    language: String,
    leading_silence_samples: usize,
    num_threads: i32,
    session_config: String,
    speech_detector: String,
    pcm: Vec<u8>,
}

impl Request {
    fn key(&self) -> String {
        [
            self.library.as_str(),
            self.model_directory.as_str(),
            self.engine.name(),
            &self.num_threads.to_string(),
            self.session_config.as_str(),
        ]
        .join("\n")
    }
}

struct Loaded {
    key: String,
    api: &'static Api,
    recognizer: Recognizer<'static>,
    engine: Engine,
    model_directory: String,
    language: String,
    num_threads: i32,
    provider: String,
    finished: Vec<FinishedPart>,
}

struct FinishedPart {
    fingerprint: u64,
    text: String,
}

fn fingerprint(part: &[f32], language: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    language.hash(&mut hasher);
    part.len().hash(&mut hasher);
    for sample in part {
        sample.to_bits().hash(&mut hasher);
    }
    hasher.finish()
}

fn decode_parts(
    finished: &mut Vec<FinishedPart>,
    samples: &[f32],
    parts: signal::Parts,
    language: &str,
    mut decode: impl FnMut(&[f32]) -> Result<String, Failure>,
) -> Result<String, Failure> {
    let ranges = signal::split_into_parts(samples, parts);
    let mut kept = Vec::new();
    let mut text = String::new();
    for (index, (start, end)) in ranges.iter().enumerate() {
        let part = &samples[*start..*end];
        let decoded = if index + 1 == ranges.len() {
            decode(part)?
        } else {
            let fingerprint = fingerprint(part, language);
            let decoded = match finished.iter().find(|known| known.fingerprint == fingerprint) {
                Some(known) => known.text.clone(),
                None => decode(part)?,
            };
            kept.push(FinishedPart { fingerprint, text: decoded.clone() });
            decoded
        };
        text = signal::join_text(&text, &decoded);
    }
    *finished = kept;
    Ok(text)
}

#[derive(Default)]
pub struct Host {
    libraries: Libraries,
    loaded: Option<Loaded>,
}

impl Host {
    /// `accept(value, respond)`: the answer to one request, `None` for a message that is not one.
    pub fn accept(&mut self, value: &Map<String, Value>) -> Option<Map<String, Value>> {
        let id = request_id(value)?;
        let library = string(value, "library")?.to_owned();
        let speech_detector = string(value, "speechDetector")?.to_owned();
        let pcm = pcm(value)?;
        if !value.contains_key("engine") {
            let samples = signal::to_samples(&pcm, 0);
            let speech = self.has_speech(&library, &speech_detector, &samples);
            return Some(answer(id, [("speech", Value::Bool(speech))]));
        }
        let request = Request {
            engine: Engine::from_name(string(value, "engine")?)?,
            model_directory: string(value, "modelDirectory")?.to_owned(),
            language: string(value, "language")?.to_owned(),
            leading_silence_samples: integer(value, "leadingSilenceSamples", 0.0, MAXIMUM_LEADING_SILENCE_SAMPLES)? as usize,
            num_threads: integer(value, "numThreads", 1.0, MAXIMUM_THREADS)? as i32,
            session_config: string(value, "sessionConfig").filter(|config| is_session_config(config))?.to_owned(),
            library,
            speech_detector,
            pcm,
        };
        Some(match self.transcribe(&request) {
            Ok(text) => answer(id, [("text", Value::String(text))]),
            Err(failure) => answer(id, [("error", Value::String(failure.name().to_owned()))]),
        })
    }

    /// `hasSpeech(addonPath, speechDetector, samples)`: true unless the speech detector hears nothing.
    fn has_speech(&mut self, library: &str, speech_detector: &str, samples: &[f32]) -> bool {
        if speech_detector.is_empty() || !Path::new(speech_detector).exists() {
            return true;
        }
        let Ok(api) = self.libraries.load(library) else { return true };
        let mut strings = Strings::default();
        let mut config = VadModelConfig::zeroed();
        config.silero_vad.model = strings.add(speech_detector);
        config.silero_vad.threshold = 0.5;
        config.silero_vad.min_silence_duration = 0.25;
        config.silero_vad.min_speech_duration = 0.1;
        config.silero_vad.window_size = SPEECH_WINDOW_SAMPLES as i32;
        config.silero_vad.max_speech_duration = 20.0;
        config.sample_rate = SAMPLE_RATE as i32;
        config.num_threads = 1;
        config.provider = strings.add("cpu");
        config.debug = 0;
        let Some(detector) = Detector::new(api, &config, SPEECH_BUFFER_SECONDS) else { return true };
        for window in samples.chunks(SPEECH_WINDOW_SAMPLES) {
            detector.accept(window);
            if !detector.is_empty() {
                return true;
            }
        }
        detector.flush();
        !detector.is_empty()
    }

    fn transcribe(&mut self, request: &Request) -> Result<String, Failure> {
        let recording = signal::to_samples(&request.pcm, request.leading_silence_samples);
        if !self.has_speech(&request.library, &request.speech_detector, &recording) {
            return Ok(String::new());
        }
        self.recognizer_for(request)?;
        let loaded = self.loaded.as_mut().ok_or(Failure::ModelLoadFailed)?;
        use_language(loaded, &request.language);
        if request.pcm.len() < 2 {
            return Ok(String::new());
        }
        let speech = if loaded.engine == Engine::Whisper { signal::speech_only(&recording) } else { None };
        let samples = match speech {
            Some((start, end)) => &recording[start..end],
            None => &recording[..],
        };
        let parts = if loaded.engine == Engine::NemoTransducer { signal::TRANSDUCER_PARTS } else { signal::WINDOWED_PARTS };
        let mut finished = std::mem::take(&mut loaded.finished);
        let text = decode_parts(&mut finished, samples, parts, &loaded.language, |part| {
            if speech.is_some() { decode(loaded, &signal::with_end_silence(part)) } else { decode(loaded, part) }
        });
        loaded.finished = finished;
        let text = text?;
        Ok(text)
    }

    /// `recognizerFor(request)`: the recognizer of the last request, or a new one.
    fn recognizer_for(&mut self, request: &Request) -> Result<(), Failure> {
        let key = request.key();
        if self.loaded.as_ref().is_some_and(|loaded| loaded.key == key) {
            return Ok(());
        }
        self.loaded = None;
        let api = self.libraries.load(&request.library)?;
        let provider = provider_for(&request.library, &request.session_config);
        let mut strings = Strings::default();
        let config =
            recognizer_config(&mut strings, request.engine, &request.model_directory, &request.language, request.num_threads, &provider);
        let recognizer = Recognizer::new(api, &config).ok_or(Failure::ModelLoadFailed)?;
        self.loaded = Some(Loaded {
            key,
            api,
            recognizer,
            engine: request.engine,
            model_directory: request.model_directory.clone(),
            language: request.language.clone(),
            num_threads: request.num_threads,
            provider,
            finished: Vec::new(),
        });
        Ok(())
    }
}

/// `useLanguage(loaded, language)`.
fn use_language(loaded: &mut Loaded, language: &str) {
    if loaded.engine == Engine::CohereTranscribe {
        loaded.language = language.to_owned();
        return;
    }
    if loaded.engine != Engine::Whisper || loaded.language == language {
        return;
    }
    let mut strings = Strings::default();
    let config =
        recognizer_config(&mut strings, loaded.engine, &loaded.model_directory, language, loaded.num_threads, &loaded.provider);
    loaded.recognizer.set_config(&config);
    loaded.language = language.to_owned();
}

/// `recognizerConfig(engine, modelDirectory, language, session)`, filled as the addon fills it.
fn recognizer_config(
    strings: &mut Strings,
    engine: Engine,
    model_directory: &str,
    language: &str,
    num_threads: i32,
    provider: &str,
) -> OfflineRecognizerConfig {
    let file = |strings: &mut Strings, name: &str| strings.add(&Path::new(model_directory).join(name).to_string_lossy());
    let mut config = OfflineRecognizerConfig::zeroed();
    let model = &mut config.model_config;
    model.cohere_transcribe.use_punct = 1;
    model.cohere_transcribe.use_itn = 1;
    model.canary.use_pnc = 1;
    model.num_threads = num_threads;
    model.provider = strings.add(provider);
    model.debug = 0;
    config.feat_config.sample_rate = SAMPLE_RATE as i32;
    match engine {
        Engine::Whisper => {
            config.feat_config.feature_dim = 80;
            let model = &mut config.model_config;
            model.whisper.encoder = file(strings, "turbo-encoder.int8.onnx");
            model.whisper.decoder = file(strings, "turbo-decoder.onnx");
            model.whisper.language = strings.add(language);
            model.whisper.task = strings.add("transcribe");
            model.whisper.tail_paddings = -1;
            model.whisper.enable_token_timestamps = 0;
            model.whisper.enable_segment_timestamps = 0;
            model.tokens = file(strings, "turbo-tokens.txt");
        }
        Engine::CohereTranscribe => {
            config.feat_config.feature_dim = 128;
            let model = &mut config.model_config;
            model.cohere_transcribe.encoder = file(strings, "encoder.int8.onnx");
            model.cohere_transcribe.decoder = file(strings, "decoder.int8.onnx");
            model.cohere_transcribe.language = strings.add(if language.is_empty() { "en" } else { language });
            model.tokens = file(strings, "tokens.txt");
        }
        Engine::NemoTransducer => {
            config.feat_config.feature_dim = 80;
            let model = &mut config.model_config;
            model.transducer.encoder = file(strings, "encoder.int8.onnx");
            model.transducer.decoder = file(strings, "decoder.int8.onnx");
            model.transducer.joiner = file(strings, "joiner.int8.onnx");
            model.tokens = file(strings, "tokens.txt");
            model.model_type = strings.add("nemo_transducer");
        }
    }
    config
}

/// `decode(loaded, samples)`: the trimmed text of one part.
fn decode(loaded: &Loaded, samples: &[f32]) -> Result<String, Failure> {
    let language = if loaded.language.is_empty() { "en" } else { loaded.language.as_str() };
    let options: &[(&str, &str)] = match loaded.engine {
        Engine::CohereTranscribe => &[("language", language)],
        Engine::Whisper => &[("max_tokens_per_second", WHISPER_TOKENS_PER_SECOND)],
        Engine::NemoTransducer => &[],
    };
    let _ = loaded.api;
    let json = loaded.recognizer.decode(options, samples, SAMPLE_RATE as i32).ok_or(Failure::InferenceFailed)?;
    let parsed: Value = serde_json::from_str(&json).map_err(|_| Failure::InferenceFailed)?;
    let text = parsed.get("text").and_then(Value::as_str).ok_or(Failure::InferenceFailed)?;
    Ok(crate::js::trim(text).to_owned())
}

#[cfg(test)]
#[allow(unsafe_code)]
mod tests {
    use super::*;

    fn text(pointer: *const std::ffi::c_char) -> Option<String> {
        // SAFETY: the pointers of the test configs come from `Strings`, which the tests keep alive.
        (!pointer.is_null()).then(|| unsafe { std::ffi::CStr::from_ptr(pointer) }.to_string_lossy().into_owned())
    }

    #[cfg_attr(windows, ignore = "the recording has POSIX paths")]
    #[test]
    fn configs_match_the_typescript_host() {
        let mut strings = Strings::default();
        let whisper = recognizer_config(&mut strings, Engine::Whisper, "/m", "de", 4, "cpu:no-arena.cfg");
        assert_eq!(whisper.feat_config.feature_dim, 80);
        assert_eq!(text(whisper.model_config.whisper.encoder).as_deref(), Some("/m/turbo-encoder.int8.onnx"));
        assert_eq!(text(whisper.model_config.whisper.decoder).as_deref(), Some("/m/turbo-decoder.onnx"));
        assert_eq!(text(whisper.model_config.whisper.language).as_deref(), Some("de"));
        assert_eq!(whisper.model_config.whisper.tail_paddings, -1);
        assert_eq!(text(whisper.model_config.tokens).as_deref(), Some("/m/turbo-tokens.txt"));
        assert_eq!(text(whisper.model_config.provider).as_deref(), Some("cpu:no-arena.cfg"));
        assert_eq!(whisper.model_config.num_threads, 4);
        assert_eq!(text(whisper.model_config.model_type), None);
        let cohere = recognizer_config(&mut strings, Engine::CohereTranscribe, "/m", "", 2, "cpu");
        assert_eq!(cohere.feat_config.feature_dim, 128);
        assert_eq!(text(cohere.model_config.cohere_transcribe.language).as_deref(), Some("en"));
        assert_eq!((cohere.model_config.cohere_transcribe.use_punct, cohere.model_config.cohere_transcribe.use_itn), (1, 1));
        let transducer = recognizer_config(&mut strings, Engine::NemoTransducer, "/m", "en", 1, "cpu");
        assert_eq!(text(transducer.model_config.transducer.joiner).as_deref(), Some("/m/joiner.int8.onnx"));
        assert_eq!(text(transducer.model_config.model_type).as_deref(), Some("nemo_transducer"));
        assert_eq!(transducer.feat_config.sample_rate, 16_000);
        let _ = super::super::sherpa::library_name();
    }

    fn recording(seconds: usize) -> Vec<f32> {
        (0..seconds * SAMPLE_RATE).map(|index| ((index % 997) as f32 / 997.0) - 0.5).collect()
    }

    #[test]
    fn a_growing_recording_is_decoded_in_parts_and_finished_parts_only_once() {
        let whole = recording(200);
        let mut finished = Vec::new();
        let mut decoded = Vec::new();
        for seconds in 1..=200 {
            decode_parts(&mut finished, &whole[..seconds * SAMPLE_RATE], signal::TRANSDUCER_PARTS, "", |part| {
                decoded.push(part.len());
                Ok("x".to_owned())
            })
            .unwrap();
        }
        let longest = decoded.iter().max().copied().unwrap_or_default();
        assert!(longest <= signal::TRANSDUCER_PARTS.maximum_samples, "a part of {} s", longest / SAMPLE_RATE);
        let parts = signal::split_into_parts(&whole, signal::TRANSDUCER_PARTS).len();
        assert!(parts > 2 && decoded.len() < 200 + parts, "{} decodes for {parts} parts", decoded.len());
    }

    #[test]
    fn finished_parts_keep_their_text_and_another_recording_or_language_does_not_get_it() {
        let parts = signal::Parts { maximum_samples: 2 * SAMPLE_RATE, split_search_samples: SAMPLE_RATE };
        let first = recording(5);
        let mut finished = Vec::new();
        let mut number = 0;
        let mut decode = |_: &[f32]| {
            number += 1;
            Ok(number.to_string())
        };
        let text = decode_parts(&mut finished, &first, parts, "de", &mut decode).unwrap();
        let again = decode_parts(&mut finished, &first, parts, "de", &mut decode).unwrap();
        assert_eq!(text.split(' ').count(), again.split(' ').count());
        assert_eq!(text.split(' ').next(), again.split(' ').next());
        assert_ne!(text.split(' ').last(), again.split(' ').last());
        let other = decode_parts(&mut finished, &first, parts, "en", &mut decode).unwrap();
        assert_ne!(other.split(' ').next(), text.split(' ').next());
        let silence = vec![0.0; 5 * SAMPLE_RATE];
        let quiet = decode_parts(&mut finished, &silence, parts, "en", &mut decode).unwrap();
        assert_ne!(quiet.split(' ').next(), other.split(' ').next());
    }
}
