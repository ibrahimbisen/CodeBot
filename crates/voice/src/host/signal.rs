//! The sample work of the voice hosts (voice-transcription-host.ts, voice-speech-host.ts) in the same arithmetic.
use regex::Regex;
use std::sync::LazyLock;

pub const SAMPLE_RATE: usize = 16_000;
pub const SPLIT_WINDOW_SAMPLES: usize = SAMPLE_RATE / 50;
const SPEECH_ABOVE_FLOOR_DB: f64 = 10.0;
const SPEECH_BELOW_PEAK_DB: f64 = 40.0;
const SPEECH_MARGIN_SAMPLES: usize = (450 * SAMPLE_RATE) / 1_000;
pub const SPEECH_END_SILENCE_SAMPLES: usize = SAMPLE_RATE;
const DIGITAL_SILENCE_DB: f64 = -90.0;

#[derive(Debug, Clone, Copy)]
pub struct Parts {
    pub maximum_samples: usize,
    pub split_search_samples: usize,
}

pub const WINDOWED_PARTS: Parts = Parts { maximum_samples: 28 * SAMPLE_RATE, split_search_samples: 4 * SAMPLE_RATE };
pub const TRANSDUCER_PARTS: Parts = Parts { maximum_samples: 90 * SAMPLE_RATE, split_search_samples: 20 * SAMPLE_RATE };

/// `toSamples(pcm, leadingSilence)`: 16-bit little-endian PCM as floats, after `leading_silence` zero samples.
pub fn to_samples(pcm: &[u8], leading_silence: usize) -> Vec<f32> {
    let mut samples = vec![0.0f32; leading_silence + pcm.len() / 2];
    for (index, pair) in pcm.chunks_exact(2).enumerate() {
        samples[leading_silence + index] = (f64::from(i16::from_le_bytes([pair[0], pair[1]])) / 32_768.0) as f32;
    }
    samples
}

fn window_energy(samples: &[f32], start: usize) -> f64 {
    let mut energy = 0.0f64;
    for index in start..start + SPLIT_WINDOW_SAMPLES {
        let sample = f64::from(samples.get(index).copied().unwrap_or(0.0));
        energy += sample * sample;
    }
    energy
}

/// `speechOnly(samples)`: the part between the first and the last loud window, with a margin; `None` when every
/// window is quiet.
pub fn speech_only(samples: &[f32]) -> Option<(usize, usize)> {
    let frames = samples.len() / SPLIT_WINDOW_SAMPLES;
    let loudness: Vec<f64> = (0..frames)
        .map(|frame| {
            10.0 * (window_energy(samples, frame * SPLIT_WINDOW_SAMPLES) / SPLIT_WINDOW_SAMPLES as f64 + 1e-12).log10()
        })
        .collect();
    let mut sound: Vec<f64> = loudness.iter().copied().filter(|value| *value > DIGITAL_SILENCE_DB).collect();
    if sound.is_empty() {
        return None;
    }
    sound.sort_by(f64::total_cmp);
    let floor = sound[(sound.len() as f64 * 0.1).floor() as usize];
    let peak = sound[(sound.len() as f64 * 0.95).floor() as usize];
    let threshold = (floor + SPEECH_ABOVE_FLOOR_DB).max(peak - SPEECH_BELOW_PEAK_DB);
    let first = loudness.iter().position(|value| *value > threshold)?;
    let last = loudness.iter().rposition(|value| *value > threshold)?;
    let start = (first * SPLIT_WINDOW_SAMPLES).saturating_sub(SPEECH_MARGIN_SAMPLES);
    let end = samples.len().min((last + 1) * SPLIT_WINDOW_SAMPLES + SPEECH_MARGIN_SAMPLES);
    Some((start, end))
}

/// `withEndSilence(part)`.
pub fn with_end_silence(part: &[f32]) -> Vec<f32> {
    let mut padded = Vec::with_capacity(part.len() + SPEECH_END_SILENCE_SAMPLES);
    padded.extend_from_slice(part);
    padded.resize(part.len() + SPEECH_END_SILENCE_SAMPLES, 0.0);
    padded
}

/// `splitIntoParts(samples, parts)`: the ranges of the parts, each cut at the quietest window near its limit.
pub fn split_into_parts(samples: &[f32], parts: Parts) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut start = 0;
    while samples.len() - start > parts.maximum_samples {
        let limit = start + parts.maximum_samples;
        let mut end = limit;
        let mut quietest = f64::INFINITY;
        let mut window_start = limit - SPLIT_WINDOW_SAMPLES;
        while window_start >= limit - parts.split_search_samples {
            let energy = window_energy(samples, window_start);
            if energy < quietest {
                quietest = energy;
                end = window_start + SPLIT_WINDOW_SAMPLES / 2;
            }
            if window_start < SPLIT_WINDOW_SAMPLES {
                break;
            }
            window_start -= SPLIT_WINDOW_SAMPLES;
        }
        ranges.push((start, end));
        start = end;
    }
    ranges.push((start, samples.len()));
    ranges
}

static NO_SPACE_SCRIPT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Thai}\p{Script=Lao}\p{Script=Khmer}\p{Script=Myanmar}]$")
        .expect("script regex")
});

/// A character that `NO_SPACE_SCRIPT.test(text.at(-1))` or `test(text[0])` accepts: a code unit, so a character
/// outside the Basic Multilingual Plane (a surrogate half there) never is.
fn no_space(c: Option<char>) -> bool {
    c.is_some_and(|c| c.len_utf16() == 1 && NO_SPACE_SCRIPT.is_match(c.encode_utf8(&mut [0; 4])))
}

/// `joinText(left, right)`.
pub fn join_text(left: &str, right: &str) -> String {
    if left.is_empty() || right.is_empty() {
        return if left.is_empty() { right.to_owned() } else { left.to_owned() };
    }
    if no_space(left.chars().last()) && no_space(right.chars().next()) {
        format!("{left}{right}")
    } else {
        format!("{left} {right}")
    }
}

/// `toPcm(samples)` of the speech host: clamped, scaled and rounded like `Math.round`, 16-bit little-endian.
pub fn to_pcm(samples: &[f32]) -> Vec<u8> {
    let mut pcm = Vec::with_capacity(samples.len() * 2);
    for sample in samples {
        let sample = f64::from(*sample).clamp(-1.0, 1.0);
        let scaled = if sample < 0.0 { sample * 32_768.0 } else { sample * 32_767.0 };
        let value = crate::contract::to_int16(crate::js::round(scaled));
        pcm.extend_from_slice(&value.to_le_bytes());
    }
    pcm
}
