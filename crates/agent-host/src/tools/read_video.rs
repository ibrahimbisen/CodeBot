//! `read_video` (`#readVideo` of `codebot-tool-router.ts`, Electron's `VideoReader` of `src/main/video-reader.ts`): the
//! details, the captions and still frames of one video link. The tool itself is the runtime's
//! [`WebTools`] (argument checks, the answer for the model); this module is its video reader ([`WebHost`]).
//!
//! As in Electron: yt-dlp (the pinned release, downloaded once from GitHub into `<userData>/runtimes/yt-dlp/<version>`
//! and checked against its SHA-256) reads the details and the captions, and downloads the picture (at most 500 MB);
//! one read at a time; 15 minutes at most.
//!
//! Differences from Electron:
//! - The still frames and the sound come from `ffmpeg` (found on the login shell's `PATH` or in the Homebrew folders),
//!   not from a hidden browser window. Without `ffmpeg` the reading has no frames, and `framesNote` tells why; macOS
//!   then decodes the sound with its own `afconvert`.
use super::env::Res;
use super::host_env::HostEnv;
use super::request::ToolRequest;
use crate::host::AgentHost;
use base64::Engine;
use codebot_runtime::tools::net::web::{VideoFrame, VideoReading, WebHost, WebTools};
use codebot_runtime::tools::net::{BoxFuture, NetCtx, NetHandler};
use codebot_runtime::tools::{ToolCall, ToolError};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;

const YT_DLP_VERSION: &str = "2026.10.26";
const READ_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const INFO_TIMEOUT: Duration = Duration::from_secs(2 * 60);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(8 * 60);
const DECODE_TIMEOUT: Duration = Duration::from_secs(2 * 60);
const INSTALL_TIMEOUT_SECONDS: &str = "600";
const MAX_FILE_SIZE: &str = "500M";
const FRAME_LONG_SIDE: u32 = 768;
const MAX_HEIGHT: f64 = 720.0;
const TRANSCRIPT_PART_SECONDS: f64 = 60.0;
const MAX_TRANSCRIPT_SECONDS: u64 = 30 * 60;
const SAMPLE_RATE: u64 = 16_000;
const SAMPLE_BYTES: u64 = 2;
const SECOND_BYTES: u64 = SAMPLE_RATE * SAMPLE_BYTES;
const MAX_CAPTION_LENGTH: usize = 200_000;
const MAX_DESCRIPTION_LENGTH: usize = 4_000;
const MAX_REASON_LENGTH: usize = 300;
const PROTOCOLS: &[&str] = &["https", "http", "m3u8_native", "m3u8"];
const NO_FFMPEG: &str = "CodeBot needs ffmpeg to take still frames from a video, and it did not find ffmpeg on this computer. Ask the user to install ffmpeg (for example: brew install ffmpeg), then try again.";
const BAD_PICTURE: &str = "CodeBot cannot decode the picture of this video.";
const BAD_SOUND: &str = "CodeBot cannot decode the sound of this video.";
const NO_FILE: &str = "The video is larger than 500 MB, or the site gave no file to download.";
#[cfg(not(target_os = "macos"))]
const NO_SOUND_PROGRAM: &str = "CodeBot found no captions for this video, and it needs ffmpeg to hear the sound. Ask the user to install ffmpeg, then try again.";

/// `yt-dlp` of this system: the release name and its SHA-256 (`YT_DLP_RELEASES`).
fn release() -> Option<(&'static str, &'static str)> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64" | "x86_64") => {
            Some(("yt-dlp_macos", "0f922c15ccc0b83eefa1c8bc9104e434318c4bf16e408e1ee93b7745a6efe0aa"))
        }
        ("linux", "x86_64") => Some(("yt-dlp_linux", "767ba9dce7052aa196f8b12652f433d76de128ba168966fa84b6394d5e6c6795")),
        ("linux", "aarch64") => {
            Some(("yt-dlp_linux_aarch64", "e87e9533e89fe5889abaa21f5114dfe7756d6aa6219b83551add04d48b18e483"))
        }
        _ => None,
    }
}

/// `failure(reason)`: at most 300 characters.
fn failure(reason: &str) -> String {
    reason.chars().take(MAX_REASON_LENGTH).collect()
}

/// `text(value)`: a trimmed string that is not empty.
fn text(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty()).map(str::to_string)
}

/// `count(value)`: a finite number that is not negative.
fn count(value: Option<&Value>) -> Option<Value> {
    value.filter(|value| value.as_f64().is_some_and(|number| number.is_finite() && number >= 0.0)).cloned()
}

fn number(value: Option<&Value>) -> Option<f64> {
    count(value).and_then(|value| value.as_f64())
}

/// `ytDlpReason(error)`.
fn yt_dlp_reason(stderr: &str) -> String {
    let Some(line) = stderr.lines().rev().find(|line| line.starts_with("ERROR:")) else {
        return "CodeBot could not get the video from this link.".to_string();
    };
    let bot_check = regex::Regex::new(r"(?i)^ERROR:\s*\[youtube[^\]]*\].*Sign in to confirm you").expect("the bot check");
    if bot_check.is_match(line) {
        return "YouTube does not let this computer download its videos: it asks for a sign-in to show that this is not a bot. This often happens on a server. Open the video page with codebot_browser to read it.".to_string();
    }
    let prefix = regex::Regex::new(r"^ERROR:\s*(\[[^\]]*\]\s*)?([^:\s]+:\s+)?").expect("the error prefix");
    format!("CodeBot could not get the video: {}", prefix.replace(line, "").trim())
}

#[derive(Debug, Clone)]
struct Format {
    id: String,
    has_video: bool,
    has_audio: bool,
    height: f64,
    streamed: bool,
    hevc: bool,
    m4a: bool,
    bitrate: f64,
}

/// `formats(info)`.
fn formats(info: &Map<String, Value>) -> Vec<Format> {
    let hevc = regex::Regex::new(r"(?i)^(?:hvc1|hev1|h265|hevc)").expect("the HEVC codecs");
    let Some(entries) = info.get("formats").and_then(Value::as_array) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|format| {
            let format = format.as_object()?;
            let id = text(format.get("format_id"))?;
            let protocol = text(format.get("protocol")).unwrap_or_else(|| "https".to_string());
            if !PROTOCOLS.contains(&protocol.as_str()) || format.get("ext") == Some(&json!("mhtml")) {
                return None;
            }
            let has_video = format.get("vcodec") != Some(&json!("none"));
            let has_audio = format.get("acodec") != Some(&json!("none"));
            if !has_video && !has_audio {
                return None;
            }
            Some(Format {
                id,
                has_video,
                has_audio,
                height: number(format.get("height")).unwrap_or(0.0),
                streamed: protocol.starts_with("m3u8"),
                hevc: hevc.is_match(&text(format.get("vcodec")).unwrap_or_default()),
                m4a: format.get("ext") == Some(&json!("m4a")),
                bitrate: number(format.get("tbr")).or_else(|| number(format.get("abr"))).unwrap_or(0.0),
            })
        })
        .collect()
}

/// `bestPicture(candidates)`.
fn best_picture(mut candidates: Vec<&Format>) -> Option<Format> {
    let score = |format: &Format| if format.height <= MAX_HEIGHT { format.height } else { -format.height };
    candidates.sort_by(|a, b| {
        a.streamed
            .cmp(&b.streamed)
            .then(a.hevc.cmp(&b.hevc))
            .then(score(b).total_cmp(&score(a)))
            .then(a.bitrate.total_cmp(&b.bitrate))
    });
    candidates.first().map(|format| (*format).clone())
}

/// `chooseFormats(info)`: the format ids of the picture and of the sound.
fn choose_formats(info: &Map<String, Value>) -> (Option<String>, Option<String>) {
    let available = formats(info);
    if available.is_empty() {
        return (None, None);
    }
    if let Some(both) = best_picture(available.iter().filter(|f| f.has_video && f.has_audio).collect()) {
        return (Some(both.id.clone()), Some(both.id));
    }
    let picture = best_picture(available.iter().filter(|f| f.has_video).collect());
    let mut sounds: Vec<&Format> = available.iter().filter(|f| !f.has_video && f.has_audio).collect();
    sounds.sort_by(|a, b| a.streamed.cmp(&b.streamed).then(b.m4a.cmp(&a.m4a)).then(b.bitrate.total_cmp(&a.bitrate)));
    (picture.map(|f| f.id), sounds.first().map(|f| f.id.clone()))
}

/// `vttTracks(value)`.
fn vtt_tracks(value: Option<&Value>) -> Vec<String> {
    let Some(tracks) = value.and_then(Value::as_object) else {
        return Vec::new();
    };
    tracks
        .iter()
        .filter(|(key, entries)| {
            key.as_str() != "live_chat"
                && entries.as_array().is_some_and(|entries| entries.iter().any(|entry| entry.get("ext") == Some(&json!("vtt"))))
        })
        .map(|(key, _)| key.clone())
        .collect()
}

/// `captionTrack(info)`: the caption key, and whether the captions are automatic.
fn caption_track(info: &Map<String, Value>) -> Option<(String, bool)> {
    let language = text(info.get("language")).map(|language| language.to_lowercase().split('-').next().unwrap_or_default().to_string());
    let in_language = |key: &str, code: &str| {
        let key = key.to_lowercase();
        key == code || key.starts_with(&format!("{code}-"))
    };
    let written = vtt_tracks(info.get("subtitles"));
    let automatic = vtt_tracks(info.get("automatic_captions"));
    if let Some(language) = &language
        && let Some(key) = written.iter().find(|key| in_language(key, language))
    {
        return Some((key.clone(), false));
    }
    let automatic_key = automatic
        .iter()
        .find(|key| key.ends_with("-orig"))
        .or_else(|| automatic.iter().find(|key| Some(key.to_lowercase()) == language));
    if let Some(key) = automatic_key {
        return Some((key.clone(), true));
    }
    if language.is_some() {
        return None;
    }
    let other = if written.len() == 1 { written.first() } else { written.iter().find(|key| in_language(key, "en")) };
    other.map(|key| (key.clone(), false))
}

/// `entity(match, name)`.
fn entity(whole: &str, name: &str) -> String {
    let Some(code) = name.strip_prefix('#') else {
        return match name.to_lowercase().as_str() {
            "amp" => "&",
            "lt" => "<",
            "gt" => ">",
            "quot" => "\"",
            "apos" => "'",
            "nbsp" => "\u{a0}",
            _ => whole,
        }
        .to_string();
    };
    let value = match code.strip_prefix(['x', 'X']) {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => code.parse::<u32>().ok(),
    };
    value.filter(|code| *code > 0 && *code <= 0x10ffff).and_then(char::from_u32).map(String::from).unwrap_or_default()
}

/// `captionTranscript(vtt, automatic)`: the parts of one minute each, and the note.
fn caption_transcript(vtt: &str, automatic: bool) -> (Vec<(f64, String)>, Option<String>) {
    let cue_time = regex::Regex::new(r"^(?:(\d+):)?(\d{2}):(\d{2})[.,]\d{3}\s+-->").expect("the cue time");
    let tags = regex::Regex::new(r"<[^>]*>").expect("the tags");
    let entities = regex::Regex::new(r"(?i)&(#x[0-9a-f]+|#\d+|[a-z]+);").expect("the entities");
    let spaces = regex::Regex::new(r"\s+").expect("the spaces");
    let mut transcript: Vec<(f64, String)> = Vec::new();
    let mut start: Option<f64> = None;
    let mut last = String::new();
    let mut length = 0usize;
    for line in vtt.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)) {
        if let Some(time) = cue_time.captures(line) {
            let part = |index: usize| time.get(index).and_then(|found| found.as_str().parse::<f64>().ok()).unwrap_or(0.0);
            start = Some(part(1) * 3600.0 + part(2) * 60.0 + part(3));
            continue;
        }
        if line.is_empty() {
            start = None;
        }
        let Some(begin) = start else { continue };
        let words = tags.replace_all(line, "");
        let words = entities.replace_all(&words, |found: &regex::Captures<'_>| entity(&found[0], &found[1]));
        let words = spaces.replace_all(&words, " ").trim().to_string();
        if words.is_empty() || (automatic && words == last) {
            continue;
        }
        last.clone_from(&words);
        let seconds = (begin / TRANSCRIPT_PART_SECONDS).floor() * TRANSCRIPT_PART_SECONDS;
        let size = words.encode_utf16().count() + 1;
        match transcript.last_mut() {
            Some(part) if part.0 == seconds => {
                part.1.push(' ');
                part.1.push_str(&words);
            }
            _ if length >= MAX_CAPTION_LENGTH => {
                let minutes = seconds / 60.0;
                return (transcript, Some(format!("Only the captions of the first {minutes} minutes are given.")));
            }
            _ => transcript.push((seconds, words)),
        }
        length += size;
    }
    (transcript, None)
}

/// `uploadDate(value)`: `YYYYMMDD` becomes `YYYY-MM-DD`.
fn upload_date(value: Option<&Value>) -> Option<String> {
    let date = text(value)?;
    if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) {
        return Some(format!("{}-{}-{}", &date[..4], &date[4..6], &date[6..]));
    }
    Some(date)
}

/// A private temporary folder, removed when the read ends (also when it is cancelled).
struct Folder(PathBuf);

impl Folder {
    fn new() -> Result<Self, String> {
        let path = std::env::temp_dir().join(format!("codebot-video-{}", uuid::Uuid::new_v4()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&path).map_err(|_| failure("CodeBot could not make a temporary folder for the video."))?;
        Ok(Self(path))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What the media gave: the duration, the frames and the words of the sound, with their notes.
#[derive(Default)]
struct Decoded {
    duration: Option<f64>,
    frames: Vec<VideoFrame>,
    frames_note: Option<String>,
    transcript: Vec<(f64, String)>,
    transcript_note: Option<String>,
}

/// The folders of the login shell's `PATH` (`agentLaunchPath`).
async fn launch_folders() -> Vec<String> {
    crate::providers::cli::login_search_path().await.into_iter().filter(|folder| Path::new(folder).is_absolute()).collect()
}

fn find_program(folders: &[String], name: &str) -> Option<PathBuf> {
    folders
        .iter()
        .map(String::as_str)
        .chain(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"])
        .map(|folder| Path::new(folder).join(name))
        .find(|path| path.is_file())
}

struct Reader {
    host: Arc<AgentHost>,
}

impl Reader {
    /// `#ytDlp()`: the pinned yt-dlp, downloaded once.
    async fn yt_dlp(&self) -> Result<PathBuf, String> {
        let Some((name, sha256)) = release() else {
            return Err(failure("CodeBot cannot read videos on this computer."));
        };
        let folder = self.host.user_data().join("runtimes").join("yt-dlp").join(YT_DLP_VERSION);
        let executable = folder.join("yt-dlp");
        if executable.is_file() {
            return Ok(executable);
        }
        tracing::info!("Installing yt-dlp {YT_DLP_VERSION} for video reading.");
        let unavailable = "CodeBot could not download its video tool from github.com. Make sure that this computer can open github.com, then try again.";
        let staging = folder.join(format!(".download-{}", uuid::Uuid::new_v4().simple()));
        let installed = async {
            tokio::fs::create_dir_all(&folder).await.map_err(|error| error.to_string())?;
            let url = format!("https://github.com/yt-dlp/yt-dlp/releases/download/{YT_DLP_VERSION}/{name}");
            let status = Command::new("/usr/bin/curl")
                .args(["--fail", "--silent", "--show-error", "--location", "--max-time", INSTALL_TIMEOUT_SECONDS, "--output"])
                .arg(&staging)
                .arg(&url)
                .kill_on_drop(true)
                .stdin(std::process::Stdio::null())
                .output()
                .await
                .map_err(|error| error.to_string())?;
            if !status.status.success() {
                return Err(String::from_utf8_lossy(&status.stderr).trim().to_string());
            }
            let bytes = tokio::fs::read(&staging).await.map_err(|error| error.to_string())?;
            let digest: String = {
                use sha2::{Digest, Sha256};
                Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect()
            };
            if digest != sha256 {
                return Err("The yt-dlp download does not match its pinned hash.".to_string());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                tokio::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755)).await.map_err(|error| error.to_string())?;
            }
            tokio::fs::rename(&staging, &executable).await.map_err(|error| error.to_string())?;
            Ok::<_, String>(())
        }
        .await;
        let _ = tokio::fs::remove_file(&staging).await;
        match installed {
            Ok(()) => Ok(executable),
            Err(error) => {
                tracing::warn!(error = %error, "yt-dlp install failed.");
                Err(failure(unavailable))
            }
        }
    }

    async fn read(&self, url: &str, frames: u32) -> Result<VideoReading, String> {
        static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _one = LOCK.lock().await;
        match tokio::time::timeout(READ_TIMEOUT, self.read_into(url, frames)).await {
            Ok(read) => read,
            Err(_) => Err(failure("The video took more than 15 minutes to read.")),
        }
    }

    async fn read_into(&self, url: &str, frame_count: u32) -> Result<VideoReading, String> {
        let folder = Folder::new()?;
        let directory = folder.0.clone();
        let executable = self.yt_dlp().await?;
        let folders = launch_folders().await;
        let path = codebot_bridge::paths::search_path(&folders);
        let run = |args: Vec<String>, timeout: Duration| {
            let mut command = Command::new(&executable);
            command
                .args(["--ignore-config", "--no-warnings", "--no-playlist"])
                .args(args)
                .current_dir(&directory)
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true);
            codebot_bridge::process::hide_console(command.as_std_mut());
            if let Some(path) = &path {
                command.env("PATH", path);
            }
            async move {
                let output = match tokio::time::timeout(timeout, command.output()).await {
                    Ok(Ok(output)) => output,
                    Ok(Err(_)) | Err(_) => return Err(failure(&yt_dlp_reason(""))),
                };
                if output.status.success() {
                    Ok(output.stdout)
                } else {
                    Err(failure(&yt_dlp_reason(&String::from_utf8_lossy(&output.stderr))))
                }
            }
        };
        let stdout = run(vec!["--dump-single-json".into(), "--".into(), url.into()], INFO_TIMEOUT).await?;
        let Ok(info) = serde_json::from_slice::<Map<String, Value>>(&stdout) else {
            return Err(failure("CodeBot could not read the details of the video."));
        };
        if info.get("_type") == Some(&json!("playlist")) {
            return Err(failure("This link is a list of videos. Give the link of one video."));
        }
        let info_path = directory.join("info.json");
        write_private(&info_path, &stdout).map_err(|_| failure("CodeBot could not save the details of the video."))?;
        let info_arg = info_path.display().to_string();

        // `#captions`: a failure only means that there are no captions.
        let captions = match caption_track(&info) {
            None => None,
            Some((key, automatic)) => {
                let escaped = regex::escape(&key);
                let args = vec![
                    "--load-info-json".into(),
                    info_arg.clone(),
                    "--skip-download".into(),
                    if automatic { "--write-auto-subs" } else { "--write-subs" }.into(),
                    "--sub-langs".into(),
                    escaped,
                    "--sub-format".into(),
                    "vtt".into(),
                    "--output".into(),
                    directory.join("captions.%(ext)s").display().to_string(),
                ];
                let found = match run(args, INFO_TIMEOUT).await {
                    Ok(_) => read_captions(&directory, automatic),
                    Err(_) => None,
                };
                if found.is_none() {
                    tracing::warn!("Video captions did not download; the reading has no transcript.");
                }
                found.filter(|(transcript, _)| !transcript.is_empty())
            }
        };

        let known_duration = number(info.get("duration"));
        let with_sound = captions.is_none();
        let mut decoded = if frame_count == 0 && !with_sound {
            Decoded::default()
        } else {
            match self.download_and_decode(&run, &info, &info_arg, &directory, frame_count, with_sound, known_duration, &folders).await {
                Ok(decoded) => decoded,
                Err(reason) => Decoded {
                    frames_note: (frame_count > 0).then(|| reason.clone()),
                    transcript_note: with_sound.then_some(reason),
                    ..Decoded::default()
                },
            }
        };
        let (transcript, transcript_note) = captions.unwrap_or_else(|| (std::mem::take(&mut decoded.transcript), decoded.transcript_note.take()));
        let description = text(info.get("description"))
            .map(|description| description.chars().take(MAX_DESCRIPTION_LENGTH).collect::<String>());
        let duration = count(info.get("duration")).or_else(|| decoded.duration.map(|seconds| json!(seconds.round() as i64)));
        let mut details = Map::new();
        details.insert("title".into(), json!(text(info.get("title")).or_else(|| text(info.get("fulltitle")))));
        details.insert(
            "uploader".into(),
            json!(text(info.get("uploader")).or_else(|| text(info.get("channel"))).or_else(|| text(info.get("uploader_id")))),
        );
        details.insert("pageUrl".into(), json!(text(info.get("webpage_url"))));
        details.insert("durationSeconds".into(), duration.unwrap_or(Value::Null));
        details.insert("uploadDate".into(), json!(upload_date(info.get("upload_date"))));
        details.insert("viewCount".into(), count(info.get("view_count")).unwrap_or(Value::Null));
        details.insert("likeCount".into(), count(info.get("like_count")).unwrap_or(Value::Null));
        details.insert("commentCount".into(), count(info.get("comment_count")).unwrap_or(Value::Null));
        details.insert("description".into(), json!(description));
        details.insert(
            "transcript".into(),
            Value::Array(
                transcript.into_iter().map(|(seconds, text)| json!({ "seconds": seconds as i64, "text": text })).collect(),
            ),
        );
        Ok(VideoReading { details, transcript_note, frames_note: decoded.frames_note, frames: decoded.frames })
    }

    /// `#downloadAndDecode(..., withSound)`: the picture when frames are wanted, and the sound of a video without captions.
    #[allow(clippy::too_many_arguments)]
    async fn download_and_decode<F, Fut>(
        &self,
        run: &F,
        info: &Map<String, Value>,
        info_arg: &str,
        directory: &Path,
        frame_count: u32,
        with_sound: bool,
        known_duration: Option<f64>,
        folders: &[String],
    ) -> Result<Decoded, String>
    where
        F: Fn(Vec<String>, Duration) -> Fut,
        Fut: std::future::Future<Output = Result<Vec<u8>, String>>,
    {
        let (video, audio) = choose_formats(info);
        let ids = wanted_formats(video.as_deref(), audio.as_deref(), frame_count > 0, with_sound);
        if ids.is_empty() && (video.is_some() || audio.is_some()) {
            return Ok(Decoded {
                frames_note: (frame_count > 0).then(|| "The video has no picture.".into()),
                transcript_note: with_sound.then(|| "The video has no sound.".into()),
                ..Decoded::default()
            });
        }
        let mut args = vec!["--load-info-json".to_string(), info_arg.to_string()];
        if !ids.is_empty() {
            args.extend(["--format".to_string(), ids.join(",")]);
        }
        args.extend([
            "--output".to_string(),
            directory.join("media.%(format_id)s.%(ext)s").display().to_string(),
            "--no-progress".into(),
            "--no-part".into(),
            "--no-mtime".into(),
            "--max-filesize".into(),
            MAX_FILE_SIZE.into(),
        ]);
        run(args, DOWNLOAD_TIMEOUT).await?;
        let files: Vec<String> = std::fs::read_dir(directory)
            .map_err(|_| failure("CodeBot could not find the downloaded video."))?
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .collect();
        let file_of = |id: Option<&str>| {
            let prefix = match id {
                Some(id) => format!("media.{id}."),
                None if ids.is_empty() => "media.".to_string(),
                None => return None,
            };
            files.iter().find(|name| name.starts_with(&prefix)).map(|name| directory.join(name))
        };
        let (picture, sound) = (file_of(video.as_deref()), file_of(audio.as_deref()));
        if picture.is_none() && sound.is_none() {
            return Err(failure(NO_FILE));
        }
        let mut decoded = match (&picture, &video) {
            _ if frame_count == 0 => Decoded::default(),
            (Some(file), _) => decode_frames(file, frame_count, known_duration, folders).await,
            (None, Some(_)) => Decoded { frames_note: Some(NO_FILE.into()), ..Decoded::default() },
            (None, None) => Decoded { frames_note: Some("The video has no picture.".into()), ..Decoded::default() },
        };
        if with_sound {
            let (transcript, note) = match (&sound, &audio) {
                (Some(file), _) => self.hear(file, &directory.join("sound.wav"), folders).await,
                (None, Some(_)) => (Vec::new(), Some(NO_FILE.into())),
                (None, None) => (Vec::new(), Some("The video has no sound.".into())),
            };
            (decoded.transcript, decoded.transcript_note) = (transcript, note);
        }
        Ok(decoded)
    }

    async fn hear(&self, file: &Path, wav: &Path, folders: &[String]) -> (Vec<(f64, String)>, Option<String>) {
        match tokio::time::timeout(DECODE_TIMEOUT, decode_sound(file, wav, folders)).await {
            Ok(Ok(())) => {}
            Ok(Err(reason)) => return (Vec::new(), Some(reason)),
            Err(_) => return (Vec::new(), Some(BAD_SOUND.to_string())),
        }
        transcribe(wav, |part| async move {
            let audio = base64::engine::general_purpose::STANDARD.encode(part);
            let heard = super::app::call(&self.host, "voice:transcribe", json!({ "audio": { "$bytes": audio }, "onlyReadyModel": true })).await?;
            Ok(text(heard.get("text")).unwrap_or_default())
        })
        .await
    }
}

fn wanted_formats(video: Option<&str>, audio: Option<&str>, with_picture: bool, with_sound: bool) -> Vec<String> {
    let picture = video.filter(|_| with_picture);
    let sound = audio.filter(|_| with_sound);
    let mut ids: Vec<String> = picture.into_iter().chain(sound).map(str::to_string).collect();
    ids.dedup();
    ids
}

async fn decode_sound(file: &Path, wav: &Path, folders: &[String]) -> Result<(), String> {
    let mut command = match find_program(folders, "ffmpeg") {
        Some(ffmpeg) => {
            let mut command = Command::new(ffmpeg);
            command.args(["-nostdin", "-loglevel", "error", "-i"]).arg(file);
            command.args(["-vn", "-t", &(MAX_TRANSCRIPT_SECONDS + 1).to_string(), "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le", "-f", "wav"]);
            command
        }
        #[cfg(target_os = "macos")]
        None => {
            let mut command = Command::new("/usr/bin/afconvert");
            command.args(["-f", "WAVE", "-d", "LEI16@16000", "-c", "1", "--mix"]).arg(file);
            command
        }
        #[cfg(not(target_os = "macos"))]
        None => return Err(NO_SOUND_PROGRAM.to_string()),
    };
    codebot_bridge::process::hide_console(command.as_std_mut());
    let output = command.arg(wav).stdin(std::process::Stdio::null()).kill_on_drop(true).output().await;
    match output {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => {
            tracing::warn!(error = %String::from_utf8_lossy(&output.stderr).trim(), "The sound of a video did not decode.");
            Err(BAD_SOUND.to_string())
        }
        Err(error) => {
            tracing::warn!(error = %error, "The sound of a video did not decode.");
            Err(BAD_SOUND.to_string())
        }
    }
}

async fn transcribe<F, Fut>(wav: &Path, hear: F) -> (Vec<(f64, String)>, Option<String>)
where
    F: Fn(Vec<u8>) -> Fut,
    Fut: std::future::Future<Output = Result<String, String>>,
{
    let mut transcript = Vec::new();
    let Ok((mut file, length)) = samples_of(wav) else {
        return (transcript, Some(BAD_SOUND.to_string()));
    };
    if length == 0 {
        return (transcript, Some("The video has no sound that CodeBot can decode.".to_string()));
    }
    let heard = length.min(MAX_TRANSCRIPT_SECONDS * SECOND_BYTES);
    let part_length = TRANSCRIPT_PART_SECONDS as u64 * SECOND_BYTES;
    for start in (0..heard).step_by(part_length as usize) {
        let mut samples = vec![0; part_length.min(heard - start) as usize];
        if std::io::Read::read_exact(&mut file, &mut samples).is_err() {
            return (transcript, Some(BAD_SOUND.to_string()));
        }
        match hear(recording(&samples)).await {
            Ok(words) if words.is_empty() => {}
            Ok(words) => transcript.push(((start / SECOND_BYTES) as f64, words)),
            Err(error) => return (transcript, Some(failure(&format!("The sound could not be transcribed: {error}")))),
        }
    }
    let note = if length > heard {
        Some(format!("Only the first {} minutes are transcribed.", MAX_TRANSCRIPT_SECONDS / 60))
    } else if transcript.is_empty() {
        Some("No speech was heard in the video.".to_string())
    } else {
        None
    };
    (transcript, note)
}

fn samples_of(wav: &Path) -> std::io::Result<(std::fs::File, u64)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(wav)?;
    let size = file.metadata()?.len();
    let mut start = [0; 12];
    file.read_exact(&mut start)?;
    if &start[..4] != b"RIFF" || &start[8..] != b"WAVE" {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    loop {
        let mut chunk = [0; 8];
        file.read_exact(&mut chunk)?;
        let length = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        if &chunk[..4] == b"data" {
            let rest = size - file.stream_position()?;
            return Ok((file, length.min(rest) / SAMPLE_BYTES * SAMPLE_BYTES));
        }
        file.seek(SeekFrom::Current((length + length % 2) as i64))?;
    }
}

fn recording(samples: &[u8]) -> Vec<u8> {
    let length = samples.len() as u32;
    let mut wav = Vec::with_capacity(44 + samples.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + length).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&(SAMPLE_RATE as u32).to_le_bytes());
    wav.extend_from_slice(&(SECOND_BYTES as u32).to_le_bytes());
    wav.extend_from_slice(&(SAMPLE_BYTES as u16).to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&length.to_le_bytes());
    wav.extend_from_slice(samples);
    wav
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(bytes)
}

fn read_captions(directory: &Path, automatic: bool) -> Option<(Vec<(f64, String)>, Option<String>)> {
    let name = std::fs::read_dir(directory)
        .ok()?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .find(|name| name.starts_with("captions.") && name.ends_with(".vtt"))?;
    let vtt = std::fs::read(directory.join(name)).ok()?;
    Some(caption_transcript(&String::from_utf8_lossy(&vtt), automatic))
}

/// The length of the video by `ffprobe`, next to `ffmpeg`.
async fn probe_duration(ffmpeg: &Path, file: &Path) -> Option<f64> {
    let ffprobe = ffmpeg.with_file_name("ffprobe");
    let mut command = Command::new(ffprobe);
    codebot_bridge::process::hide_console(command.as_std_mut());
    let output = command
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "default=noprint_wrappers=1:nokey=1"])
        .arg(file)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    String::from_utf8_lossy(&output.stdout).trim().parse::<f64>().ok().filter(|seconds| seconds.is_finite() && *seconds > 0.0)
}

/// The still frames (`codebotVideo.frames` of the decoder page): `count` frames in the middle of equal parts, at most
/// 768 pixels on the long side, as JPEG.
async fn decode_frames(file: &Path, frame_count: u32, known_duration: Option<f64>, folders: &[String]) -> Decoded {
    let Some(ffmpeg) = find_program(folders, "ffmpeg") else {
        return Decoded { frames_note: Some(NO_FFMPEG.to_string()), ..Decoded::default() };
    };
    let work = async {
        let duration = match known_duration.filter(|seconds| *seconds > 0.0) {
            Some(seconds) => Some(seconds),
            None => probe_duration(&ffmpeg, file).await,
        };
        let times: Vec<f64> = match duration {
            Some(duration) => (0..frame_count).map(|index| duration * (f64::from(index) + 0.5) / f64::from(frame_count)).collect(),
            None => vec![0.0],
        };
        let scale = format!("scale=w='min({FRAME_LONG_SIDE},iw)':h='min({FRAME_LONG_SIDE},ih)':force_original_aspect_ratio=decrease");
        let mut frames = Vec::new();
        for time in times {
            let mut command = Command::new(&ffmpeg);
            codebot_bridge::process::hide_console(command.as_std_mut());
            let output = command
                .args(["-nostdin", "-loglevel", "error", "-ss", &format!("{time:.3}"), "-i"])
                .arg(file)
                .args(["-frames:v", "1", "-vf", &scale, "-q:v", "4", "-f", "image2", "-c:v", "mjpeg", "pipe:1"])
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true)
                .output()
                .await
                .map_err(|error| error.to_string())?;
            if !output.status.success() || output.stdout.is_empty() {
                return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
            }
            frames.push(VideoFrame {
                seconds: (time * 10.0).round() / 10.0,
                image_url: format!("data:image/jpeg;base64,{}", base64::engine::general_purpose::STANDARD.encode(&output.stdout)),
            });
        }
        Ok::<_, String>((duration, frames))
    };
    match tokio::time::timeout(DECODE_TIMEOUT, work).await {
        Ok(Ok((duration, frames))) => Decoded { duration, frames, ..Decoded::default() },
        Ok(Err(error)) => {
            tracing::warn!(error = %error, "Video decode step failed.");
            Decoded { frames_note: Some(BAD_PICTURE.to_string()), ..Decoded::default() }
        }
        Err(_) => Decoded { frames_note: Some(BAD_PICTURE.to_string()), ..Decoded::default() },
    }
}

/// The video reader of [`WebTools`].
struct HostWeb {
    host: Arc<AgentHost>,
}

impl WebHost for HostWeb {
    fn search_web<'a>(&'a self, _agent_id: &'a str, _query: &'a str) -> BoxFuture<'a, Result<String, String>> {
        // `web_search` has its own route (`tools::web_search`).
        Box::pin(std::future::ready(Err(crate::texts::text("error.app.notReady"))))
    }

    fn has_video_reader(&self) -> bool {
        true
    }

    fn read_video<'a>(&'a self, url: &'a str, frames: u32) -> BoxFuture<'a, Result<VideoReading, String>> {
        Box::pin(async move { Reader { host: Arc::clone(&self.host) }.read(url, frames).await })
    }

    fn redact_mcp(&self, text: &str) -> String {
        self.host.redact_mcp(text)
    }
}

/// `#readVideo(params)`.
pub async fn handle(env: &HostEnv, request: &ToolRequest, params: &Value, sender: &str) -> Res<Value> {
    let Some(call) = ToolCall::from_json(params) else {
        return Err(ToolError::Failed(crate::texts::text("error.agent.toolRequestInvalid")));
    };
    let tools = WebTools::new(Arc::new(HostWeb { host: Arc::clone(env.host()) }));
    let ctx = NetCtx { call: &call, sender: Some(sender), cancel: &request.signal };
    Ok(tools.handle(ctx).await?.unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::{BAD_SOUND, SECOND_BYTES, caption_track, caption_transcript, choose_formats, recording, transcribe, wanted_formats, yt_dlp_reason};
    use serde_json::json;
    use std::sync::Mutex;

    #[test]
    fn captions_become_parts_of_one_minute() {
        let vtt = "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nHello &amp; <c>welcome</c>\n\n00:00:03.000 --> 00:00:04.000\nHello &amp; <c>welcome</c>\n\n01:05.000 --> 01:06.000\nNext&#33;\n";
        let (transcript, note) = caption_transcript(vtt, true);
        assert_eq!(transcript, vec![(0.0, "Hello & welcome".to_string()), (60.0, "Next!".to_string())]);
        assert_eq!(note, None);
    }

    #[test]
    fn the_track_of_the_video_language_comes_first() {
        let info = json!({
            "language": "en-US",
            "subtitles": { "de": [{ "ext": "vtt" }], "en": [{ "ext": "vtt" }] },
            "automatic_captions": { "en-orig": [{ "ext": "vtt" }] },
        });
        assert_eq!(caption_track(info.as_object().expect("info")), Some(("en".to_string(), false)));
    }

    #[test]
    fn a_format_with_both_parts_wins() {
        let info = json!({ "formats": [
            { "format_id": "a", "vcodec": "none", "acodec": "mp4a", "ext": "m4a" },
            { "format_id": "v", "vcodec": "avc1", "acodec": "none", "height": 1080 },
            { "format_id": "b", "vcodec": "avc1", "acodec": "mp4a", "height": 360 },
        ] });
        assert_eq!(choose_formats(info.as_object().expect("info")), (Some("b".into()), Some("b".into())));
    }

    #[test]
    fn only_the_needed_files_are_downloaded() {
        assert_eq!(wanted_formats(Some("v"), Some("a"), true, true), ["v", "a"]);
        assert_eq!(wanted_formats(Some("b"), Some("b"), true, true), ["b"]);
        assert_eq!(wanted_formats(Some("v"), Some("a"), false, true), ["a"]);
        assert_eq!(wanted_formats(Some("v"), Some("a"), true, false), ["v"]);
        assert!(wanted_formats(None, Some("a"), true, false).is_empty());
    }

    #[tokio::test]
    async fn the_sound_becomes_text_in_parts_of_one_minute() {
        let folder = tempfile::tempdir().expect("a folder");
        let file = folder.path().join("sound.wav");
        let samples = vec![1; (150 * SECOND_BYTES) as usize];
        let mut wav = recording(&samples);
        wav.splice(36..36, *b"FLLR\x03\0\0\0abc\0");
        std::fs::write(&file, &wav).expect("the sound");
        let parts = Mutex::new(Vec::new());
        let hear = |part: Vec<u8>| {
            let mut parts = parts.lock().expect("the parts");
            parts.push(part);
            let words = if parts.len() == 2 { String::new() } else { format!("part {}", parts.len()) };
            async move { Ok(words) }
        };
        let (transcript, note) = transcribe(&file, hear).await;
        assert_eq!(transcript, vec![(0.0, "part 1".to_string()), (120.0, "part 3".to_string())]);
        assert_eq!(note, None);
        let parts = parts.into_inner().expect("the parts");
        assert_eq!(parts.iter().map(Vec::len).collect::<Vec<_>>(), [60 * SECOND_BYTES as usize + 44, 60 * SECOND_BYTES as usize + 44, 30 * SECOND_BYTES as usize + 44]);
        assert_eq!(parts[2], recording(&samples[..(30 * SECOND_BYTES) as usize]));

        let (transcript, note) = transcribe(&file, |_| async { Err("no model".to_string()) }).await;
        assert!(transcript.is_empty());
        assert_eq!(note.as_deref(), Some("The sound could not be transcribed: no model"));
        let (_, note) = transcribe(&file, |_| async { Ok(String::new()) }).await;
        assert_eq!(note.as_deref(), Some("No speech was heard in the video."));

        std::fs::write(&file, b"not a recording").expect("the sound");
        assert_eq!(transcribe(&file, |_| async { Ok(String::new()) }).await.1.as_deref(), Some(BAD_SOUND));
    }

    #[test]
    fn the_reason_is_the_last_error_line() {
        assert_eq!(
            yt_dlp_reason("WARNING: x\nERROR: [generic] abc: Unsupported URL: https://x"),
            "CodeBot could not get the video: Unsupported URL: https://x"
        );
        assert_eq!(yt_dlp_reason(""), "CodeBot could not get the video from this link.");
    }
}
