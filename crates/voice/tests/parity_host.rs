//! The sample work of the voice hosts against the TypeScript hosts (`tests/ts/record-voice.ts`): speech trimming,
//! the parts of long recordings, PCM conversion and the joining of part texts.
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use codebot_voice::host::signal;
use serde_json::Value;

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/ts-voice-host.json")).expect("ts-voice-host.json")
}

fn cases() -> Value {
    serde_json::from_str(include_str!("ts/voice-cases.json")).expect("voice-cases.json")
}

/// The generator of the recorder: a linear congruential sequence of 32-bit numbers.
fn lcg(seed: u64) -> impl FnMut() -> u64 {
    let mut state = seed & 0xffff_ffff;
    move || {
        state = (state * 1_664_525 + 1_013_904_223) % 4_294_967_296;
        state
    }
}

/// `signal(spec)` of the recorder, in the same arithmetic.
fn generate(spec: &Value) -> Vec<f32> {
    let segments = spec["segments"].as_array().cloned().unwrap_or_default();
    let count = |segment: &Value| codebot_voice::js::round(segment["seconds"].as_f64().unwrap() * 16_000.0) as usize;
    let total: usize = segments.iter().map(count).sum();
    let mut samples = vec![0.0f32; total];
    let mut next = lcg(spec["seed"].as_u64().unwrap());
    let noise_level = spec["noise"].as_f64().unwrap();
    let mut index = 0;
    for segment in &segments {
        for offset in 0..count(segment) {
            let random = next() as f64;
            let kind = segment["kind"].as_str().unwrap();
            if kind != "zero" {
                let noise = (random / 4_294_967_296.0 - 0.5) * 2.0 * noise_level;
                let mut value = noise;
                if kind == "tone" {
                    let period = segment["period"].as_f64().unwrap();
                    let phase = (offset as f64 % period) / period;
                    let triangle = if phase < 0.5 { 4.0 * phase - 1.0 } else { 3.0 - 4.0 * phase };
                    value += triangle * segment["amplitude"].as_f64().unwrap();
                }
                samples[index] = value as f32;
            }
            index += 1;
        }
    }
    samples
}

fn ranges(list: &[(usize, usize)], offset: usize) -> Value {
    Value::Array(list.iter().map(|(start, end)| serde_json::json!([start + offset, end + offset])).collect())
}

#[test]
fn speech_trimming_and_parts_match_the_typescript_host() {
    let recorded = fixture();
    let specs = cases()["signals"].as_array().cloned().unwrap();
    let records = recorded["signals"].as_array().unwrap();
    assert_eq!(specs.len(), records.len());
    for (spec, record) in specs.iter().zip(records) {
        let name = record["name"].as_str().unwrap();
        let recording = generate(spec);
        assert_eq!(recording.len() as u64, record["samples"].as_u64().unwrap(), "{name}");
        let speech = signal::speech_only(&recording);
        let speech_json = speech.map_or(Value::Null, |(start, end)| serde_json::json!([start, end]));
        assert_eq!(speech_json, record["speech"], "{name} speech");
        let (offset, base) = match speech {
            Some((start, end)) => (start, &recording[start..end]),
            None => (0, &recording[..]),
        };
        assert_eq!(ranges(&signal::split_into_parts(base, signal::WINDOWED_PARTS), offset), record["whisperParts"], "{name} whisper parts");
        let ninety_seconds = signal::Parts { maximum_samples: 90 * 16_000, split_search_samples: 20 * 16_000 };
        assert_eq!(
            ranges(&signal::split_into_parts(&recording, ninety_seconds), 0),
            record["transducerParts"],
            "{name} transducer parts"
        );
    }
}

#[test]
fn pcm_conversions_match_the_typescript_hosts() {
    let recorded = fixture();
    for record in recorded["samples"].as_array().unwrap() {
        let pcm = STANDARD.decode(record["pcm"].as_str().unwrap()).unwrap();
        let leading = record["leadingSilence"].as_u64().unwrap() as usize;
        let samples = signal::to_samples(&pcm, leading);
        let expected: Vec<f64> = record["samples"].as_array().unwrap().iter().map(|value| value.as_f64().unwrap()).collect();
        let actual: Vec<f64> = samples.iter().map(|sample| f64::from(*sample)).collect();
        assert_eq!(actual, expected, "toSamples of {} bytes", pcm.len());
    }
    for record in recorded["pcm"].as_array().unwrap() {
        let values: Vec<f32> = record["values"].as_array().unwrap().iter().map(|value| value.as_f64().unwrap() as f32).collect();
        let expected = STANDARD.decode(record["pcm"].as_str().unwrap()).unwrap();
        assert_eq!(signal::to_pcm(&values), expected, "toPcm of {values:?}");
    }
}

#[test]
fn generated_pcm_matches_the_recorder() {
    let cases = cases();
    let recorded = fixture();
    for (case, record) in cases["samples"].as_array().unwrap().iter().zip(recorded["samples"].as_array().unwrap()) {
        let mut next = lcg(case["seed"].as_u64().unwrap());
        let bytes: Vec<u8> = (0..case["bytes"].as_u64().unwrap()).map(|_| (next() >> 24) as u8).collect();
        assert_eq!(STANDARD.encode(bytes), record["pcm"].as_str().unwrap());
    }
}

#[test]
fn part_texts_join_like_the_typescript_host() {
    for record in fixture()["joins"].as_array().unwrap() {
        let (left, right) = (record["left"].as_str().unwrap(), record["right"].as_str().unwrap());
        assert_eq!(signal::join_text(left, right), record["joined"].as_str().unwrap(), "{left:?} + {right:?}");
    }
}
