//! `provider-runtime-releases.ts`: the newest release of each provider CLI (GitHub, npm, the vendors' manifests) and
//! `app-update/provider-blocklist.ts` (the CLI versions that the app must not use).
use crate::descriptors::{self, ArchiveDigest, RuntimeSpec, Target};
use crate::failure::{Failure, Result};
use crate::http::{ChunkError, HttpClient, Request, Response, read_limited_body};
use crate::lock::RuntimeLock;
use base64::Engine;
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const USER_AGENT: (&str, &str) = ("User-Agent", "CodeBot-runtime-installer");
const MAX_LIST_BYTES: usize = 262_144;

fn pattern(cell: &'static OnceLock<Regex>, source: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(source).expect("release pattern"))
}

fn is_version(text: &str) -> bool {
    static VERSION: OnceLock<Regex> = OnceLock::new();
    pattern(&VERSION, r"^[0-9]+\.[0-9]+\.[0-9]+$").is_match(text)
}

fn invalid() -> Failure {
    Failure::text("error.provider.nativeArchiveInvalid")
}

/// The calls of one release lookup.
pub struct Lookup<'a> {
    pub http: &'a HttpClient,
    pub cancel: &'a CancellationToken,
}

impl Lookup<'_> {
    async fn send(&self, url: &str, headers: &[(&str, &str)]) -> Result<Response> {
        let mut all = vec![(USER_AGENT.0.to_owned(), USER_AGENT.1.to_owned())];
        for (name, value) in headers {
            all.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
            all.push(((*name).to_owned(), (*value).to_owned()));
        }
        self.http
            .fetch(Request {
                url: url.to_owned(),
                headers: all,
                timeout: Some(REQUEST_TIMEOUT),
                cancel: Some(self.cancel.clone()),
                manual_redirect: false,
            method: None,
            body: None,
            })
            .await
            .map_err(|error| error.into_failure())
    }

    /// `requestEffect(fetch, url, headers)`.
    async fn request(&self, url: &str, headers: &[(&str, &str)]) -> Result<Response> {
        let mut response = self.send(url, headers).await?;
        if !response.ok() {
            response.cancel_body();
            return Err(Failure::text_with("error.provider.releaseCheckHttp", &[("status", response.status.to_string())]));
        }
        Ok(response)
    }

    /// `readTextEffect(response)`.
    async fn read_text(&self, response: &mut Response) -> Result<String> {
        let value = read_limited_body(response, &crate::texts::text("error.provider.releaseMetadataTooLarge")).await?;
        Ok(value.map(|bytes| decode_text(&bytes)).unwrap_or_default())
    }

    /// `fetchJsonEffect(fetch, url, headers)`.
    async fn json(&self, url: &str, headers: &[(&str, &str)]) -> Result<Map<String, Value>> {
        let mut response = self.request(url, headers).await?;
        let text = self.read_text(&mut response).await?;
        let value: Value = serde_json::from_str(&text).map_err(|error| Failure::named("SyntaxError", error.to_string()))?;
        match value {
            Value::Object(object) => Ok(object),
            _ => Err(Failure::text("error.provider.releaseMetadataNotObject")),
        }
    }

    /// `downloadSizeEffect(fetch, url)`.
    async fn download_size(&self, url: &str) -> Result<u64> {
        let mut response = self.send(url, &[("Range", "bytes=0-0")]).await?;
        response.cancel_body();
        static RANGE_TOTAL: OnceLock<Regex> = OnceLock::new();
        let total = if response.status == 206 {
            response
                .header("content-range")
                .and_then(|range| pattern(&RANGE_TOTAL, r"/([0-9]+)$").captures(&range).map(|c| c[1].to_owned()))
                .and_then(|digits| digits.parse::<f64>().ok())
        } else {
            match response.header("content-length") {
                None => Some(0.0),
                Some(length) => crate::http::js_number(&length),
            }
        };
        match total {
            Some(total) if response.ok() && total > 0.0 && total <= 9_007_199_254_740_991.0 && total.fract() == 0.0 => {
                Ok(total as u64)
            }
            _ => Err(Failure::text("error.provider.releaseSizeUnknown")),
        }
    }

    /// `npmArtifactEffect(fetch, registry, packageName, version)`: package version, tarball, digest and size.
    async fn npm_artifact(&self, registry: &str, package: &str, version: &str) -> Result<(String, String, ArchiveDigest, u64)> {
        let manifest = self.json(&format!("{registry}/{package}/{version}"), &[]).await?;
        let dist = manifest.get("dist").and_then(Value::as_object);
        let package_version = manifest.get("version").and_then(Value::as_str).map(str::to_owned);
        let tarball = dist.and_then(|dist| dist.get("tarball")).and_then(Value::as_str).map(str::to_owned);
        let integrity = dist.and_then(|dist| dist.get("integrity")).and_then(Value::as_str).and_then(sha512_hex);
        let prefix = format!("{registry}/{package}/-/");
        match (package_version, tarball, integrity) {
            (Some(package_version), Some(tarball), Some(integrity)) if is_version(&package_version) && tarball.starts_with(&prefix) => {
                let bytes = self.download_size(&tarball).await?;
                Ok((package_version, tarball, ArchiveDigest { algorithm: "sha512", hex: integrity }, bytes))
            }
            _ => Err(Failure::text_with("error.provider.releaseNoDownload", &[("name", package.to_owned())])),
        }
    }
}

/// `new TextDecoder().decode(bytes)`: UTF-8 with replacement characters, a leading byte order mark removed.
pub fn decode_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned()
}

/// `sha512Hex(integrity)`.
fn sha512_hex(integrity: &str) -> Option<String> {
    static INTEGRITY: OnceLock<Regex> = OnceLock::new();
    let captures = pattern(&INTEGRITY, r"^sha512-([A-Za-z0-9+/]{86}==)$").captures(integrity)?;
    base64::engine::general_purpose::STANDARD.decode(&captures[1]).ok().map(hex::encode)
}

/// `versionFromTag(tag, prefix)`.
fn version_from_tag(tag: &str, prefix: &str) -> Option<String> {
    let version = tag.strip_prefix(prefix).unwrap_or("");
    is_version(version).then(|| version.to_owned())
}

/// `isNumber(value) && value > 0` as a byte count.
fn positive_size(value: Option<&Value>) -> Option<u64> {
    let number = value?.as_f64()?;
    (number > 0.0 && number.fract() == 0.0 && number <= 9_007_199_254_740_991.0).then_some(number as u64)
}

fn find_asset<'a>(release: &'a Map<String, Value>, name: &str) -> Option<&'a Map<String, Value>> {
    release
        .get("assets")?
        .as_array()?
        .iter()
        .find(|entry| entry.as_object().is_some_and(|entry| entry.get("name").and_then(Value::as_str) == Some(name)))?
        .as_object()
}

fn github_digest(asset: &Map<String, Value>) -> Option<String> {
    static DIGEST: OnceLock<Regex> = OnceLock::new();
    let digest = asset.get("digest")?.as_str()?;
    pattern(&DIGEST, r"^sha256:([a-f0-9]{64})$").captures(digest).map(|c| c[1].to_owned())
}

fn latest(mut pinned: RuntimeSpec, version: String, url: String, digest: Option<ArchiveDigest>, bytes: u64) -> RuntimeSpec {
    pinned.latest = true;
    pinned.package_version = version.clone();
    pinned.version = version;
    pinned.url = url;
    pinned.archive_digest = digest;
    pinned.download_bytes = bytes;
    pinned
}

fn extension(target: Target) -> &'static str {
    if target.windows() { "zip" } else { "tar.gz" }
}

fn acp_registry_target(target: Target) -> &'static str {
    match target {
        Target::DarwinArm64 => "darwin-aarch64",
        Target::DarwinX64 => "darwin-x86_64",
        Target::LinuxX64 => "linux-x86_64",
        Target::LinuxArm64 => "linux-aarch64",
        Target::Win32X64 => "windows-x86_64",
    }
}

/// `latestGitHubAsset(fetch, repo, assetNameOf, pinned, tagPrefix)`.
async fn latest_github_asset(
    lookup: &Lookup<'_>,
    repo: &str,
    asset_name_of: impl Fn(&str) -> String,
    pinned: RuntimeSpec,
    tag_prefix: &str,
) -> Result<RuntimeSpec> {
    let release = lookup
        .json(&format!("https://api.github.com/repos/{repo}/releases/latest"), &[("Accept", "application/vnd.github+json")])
        .await?;
    let version = release.get("tag_name").and_then(Value::as_str).and_then(|tag| version_from_tag(tag, tag_prefix)).ok_or_else(invalid)?;
    let asset_name = asset_name_of(&version);
    let asset = find_asset(&release, &asset_name).ok_or_else(invalid)?;
    let hex = github_digest(asset).ok_or_else(invalid)?;
    let size = positive_size(asset.get("size")).ok_or_else(invalid)?;
    let url = format!("https://github.com/{repo}/releases/download/{tag_prefix}{version}/{asset_name}");
    Ok(latest(pinned, version, url, Some(ArchiveDigest { algorithm: "sha256", hex }), size))
}

/// `latestRelease(provider, { target, lock, fetch })`.
pub async fn latest_release(provider: &'static str, target: Target, lock: &RuntimeLock, lookup: &Lookup<'_>) -> Result<RuntimeSpec> {
    let pinned = descriptors::spec(provider, target, lock);
    let t = target.as_str();
    match provider {
        "pi" => {
            let name = format!("pi-{}.{}", t.replacen("win32", "windows", 1), extension(target));
            latest_github_asset(lookup, "earendil-works/pi", |_| name.clone(), pinned, "v").await
        }
        "copilot" => {
            let name = format!("copilot-{t}.{}", extension(target));
            latest_github_asset(lookup, "github/copilot-cli", |_| name.clone(), pinned, "v").await
        }
        "mistral" => {
            let name_of = |version: &str| format!("vibe-acp-{}-{version}.{}", acp_registry_target(target), extension(target));
            latest_github_asset(lookup, "mistralai/mistral-vibe", name_of, pinned, "v").await
        }
        "antigravity" => {
            let platform = match target {
                Target::DarwinArm64 => "mac_arm64",
                Target::DarwinX64 => "mac_x64",
                Target::LinuxX64 => "linux_x64",
                Target::LinuxArm64 => "linux_arm64",
                Target::Win32X64 => "windows_x64",
            };
            let name = format!("agy_cli_{platform}.{}", extension(target));
            latest_github_asset(lookup, "google-antigravity/antigravity-cli", |_| name.clone(), pinned, "").await
        }
        "muse" => latest_muse(target, pinned, lookup).await,
        "devin" => latest_devin(target, pinned, lookup).await,
        "codex" => {
            let api = lock.text("codex", "repository").replacen("https://github.com/", "https://api.github.com/repos/", 1);
            let release = lookup.json(&format!("{api}/releases/latest"), &[("Accept", "application/vnd.github+json")]).await?;
            let version = release.get("tag_name").and_then(Value::as_str).and_then(|tag| version_from_tag(tag, "rust-v"));
            let (Some(version), true) = (version, release.get("assets").is_some_and(Value::is_array)) else {
                return Err(Failure::text("error.provider.codexReleaseShape"));
            };
            let name = lock.artifact_text("codex", t, "asset");
            let asset = find_asset(&release, &name);
            let found = asset.and_then(|asset| Some((github_digest(asset)?, positive_size(asset.get("size"))?)));
            let Some((hex, size)) = found else {
                return Err(Failure::text("error.provider.codexReleaseNoDownload"));
            };
            let url = format!(
                "{}/releases/download/{}/{name}",
                lock.text("codex", "repository"),
                descriptors::encode_uri_component(&descriptors::codex_tag(&version))
            );
            Ok(latest(pinned, version, url, Some(ArchiveDigest { algorithm: "sha256", hex }), size))
        }
        "claude" => {
            let registry = lock.text("claude", "registry");
            let sdk = lookup.json(&format!("{registry}/@anthropic-ai/claude-agent-sdk/latest"), &[]).await?;
            let sdk_version = sdk.get("version").and_then(Value::as_str).filter(|v| is_version(v)).map(str::to_owned);
            let cli_version = sdk.get("claudeCodeVersion").and_then(Value::as_str).filter(|v| is_version(v)).map(str::to_owned);
            let (Some(sdk_version), Some(cli_version)) = (sdk_version, cli_version) else {
                return Err(Failure::text("error.provider.claudeReleaseShape"));
            };
            let package = lock.artifact_text("claude", t, "package");
            let (package_version, url, digest, bytes) = lookup.npm_artifact(&registry, &package, &sdk_version).await?;
            let mut spec = latest(pinned, cli_version, url, Some(digest), bytes);
            spec.package_version = package_version;
            Ok(spec)
        }
        "opencode" => {
            let registry = lock.text("opencode", "registry");
            let package = descriptors::OPENCODE_CLI_PACKAGE;
            let umbrella = lookup.json(&format!("{registry}/{package}/latest"), &[]).await?;
            let Some(version) = umbrella.get("version").and_then(Value::as_str).filter(|v| is_version(v)) else {
                return Err(Failure::text_with("error.provider.releaseNoDownload", &[("name", package.to_owned())]));
            };
            let artifact = lock.artifact_text("opencode", t, "package");
            let (package_version, url, digest, bytes) = lookup.npm_artifact(&registry, &artifact, version).await?;
            Ok(latest(pinned, package_version, url, Some(digest), bytes))
        }
        "grok" => {
            let distribution = lock.text("grok", "distribution");
            let mut response = lookup.request(&format!("{distribution}/stable"), &[]).await?;
            let version = crate::versions::js_trim(&lookup.read_text(&mut response).await?).to_owned();
            if !is_version(&version) {
                return Err(Failure::text("error.provider.grokReleaseVersion"));
            }
            let asset = lock.artifact_text("grok", t, "asset").replacen(
                &format!("grok-{}-", lock.text("grok", "version")),
                &format!("grok-{version}-"),
                1,
            );
            let url = format!("{distribution}/{asset}");
            let bytes = lookup.download_size(&url).await?;
            Ok(latest(pinned, version, url, None, bytes))
        }
        "cursor" => latest_cursor(target, pinned, lock, lookup).await,
        "cline" => {
            let registry = lock.text("cline", "registry");
            let package = lock.artifact_text("cline", t, "package");
            let (package_version, url, digest, bytes) = lookup.npm_artifact(&registry, &package, "latest").await?;
            Ok(latest(pinned, package_version, url, Some(digest), bytes))
        }
        _ => {
            let release = lookup
                .json("https://api.github.com/repos/MoonshotAI/kimi-cli/releases/latest", &[("Accept", "application/vnd.github+json")])
                .await?;
            let version = release.get("tag_name").and_then(Value::as_str).filter(|tag| is_version(tag)).ok_or_else(invalid)?.to_owned();
            let name = descriptors::kimi_asset_name(&version, target);
            let asset = find_asset(&release, &name).ok_or_else(invalid)?;
            let hex = github_digest(asset).ok_or_else(invalid)?;
            let size = positive_size(asset.get("size")).ok_or_else(invalid)?;
            let url = format!(
                "{}/releases/download/{}/{name}",
                lock.text("kimi", "repository"),
                descriptors::encode_uri_component(&version)
            );
            Ok(latest(pinned, version, url, Some(ArchiveDigest { algorithm: "sha256", hex }), size))
        }
    }
}

fn parse_url(text: &str) -> Result<url::Url> {
    url::Url::parse(text).map_err(|_| Failure { code: Some("ERR_INVALID_URL".into()), ..Failure::named("TypeError", "Invalid URL") })
}

fn query_value(url: &url::Url, name: &str) -> Option<String> {
    url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.into_owned())
}

async fn latest_muse(target: Target, pinned: RuntimeSpec, lookup: &Lookup<'_>) -> Result<RuntimeSpec> {
    static CHANNEL: OnceLock<Regex> = OnceLock::new();
    static CHECKSUM: OnceLock<Regex> = OnceLock::new();
    let channel = lookup.json("https://api.meta.ai/muse-code/channels/muse-stable", &[]).await?;
    let version = channel
        .get("version")
        .and_then(Value::as_str)
        .filter(|version| pattern(&CHANNEL, r"^[0-9]+\.[0-9]+\.[0-9]+-R[0-9]+(?:\.[0-9]+)?$").is_match(version))
        .ok_or_else(invalid)?
        .to_owned();
    let base = format!(
        "https://lookaside.facebook.com/lookaside/muse/download/?channel=muse&version={}&file=",
        descriptors::encode_uri_component(&version)
    );
    let manifest = lookup.json(&format!("{base}manifest.json"), &[]).await?;
    let key = match target {
        Target::DarwinArm64 => "aarch64_macos",
        Target::DarwinX64 => "x86_macos",
        Target::LinuxArm64 => "aarch64_linux",
        Target::LinuxX64 => "x86_linux",
        Target::Win32X64 => "x86_windows",
    };
    let asset = manifest.get("artifacts").and_then(Value::as_object).and_then(|artifacts| artifacts.get(key)).and_then(Value::as_object);
    let valid = manifest.get("version").and_then(Value::as_str) == Some(version.as_str())
        && manifest.get("checksum_algorithm").and_then(Value::as_str) == Some("sha256");
    let asset = asset.filter(|_| valid).ok_or_else(invalid)?;
    let checksum = asset
        .get("checksum")
        .and_then(Value::as_str)
        .filter(|checksum| pattern(&CHECKSUM, r"^[a-f0-9]{64}$").is_match(checksum))
        .ok_or_else(invalid)?
        .to_owned();
    let size = positive_size(asset.get("size")).ok_or_else(invalid)?;
    let address = asset.get("url").and_then(Value::as_str).ok_or_else(invalid)?;
    let url = parse_url(address)?;
    if url.origin().ascii_serialization() != "https://lookaside.facebook.com"
        || url.path() != "/lookaside/muse/download/"
        || query_value(&url, "version").as_deref() != Some(version.as_str())
        || query_value(&url, "channel").as_deref() != Some("muse")
    {
        return Err(invalid());
    }
    let mut spec = latest(pinned, version, url.to_string(), Some(ArchiveDigest { algorithm: "sha256", hex: checksum }), size);
    spec.installed_bytes = size;
    Ok(spec)
}

async fn latest_devin(target: Target, pinned: RuntimeSpec, lookup: &Lookup<'_>) -> Result<RuntimeSpec> {
    static SHA: OnceLock<Regex> = OnceLock::new();
    let manifest = lookup.json("https://static.devin.ai/cli/current/manifest.json", &[]).await?;
    let triple = match target {
        Target::DarwinArm64 => "aarch64-apple-darwin",
        Target::DarwinX64 => "x86_64-apple-darwin",
        Target::LinuxArm64 => "aarch64-unknown-linux",
        Target::LinuxX64 => "x86_64-unknown-linux",
        Target::Win32X64 => "x86_64-pc-windows",
    };
    let version = manifest.get("version").and_then(Value::as_str).filter(|v| is_version(v)).ok_or_else(invalid)?.to_owned();
    let asset = manifest.get("platforms").and_then(Value::as_object).and_then(|platforms| platforms.get(triple)).and_then(Value::as_object).ok_or_else(invalid)?;
    let sha256 = asset
        .get("sha256")
        .and_then(Value::as_str)
        .filter(|sha| pattern(&SHA, r"^[a-f0-9]{64}$").is_match(sha))
        .ok_or_else(invalid)?
        .to_owned();
    let address = asset.get("url").and_then(Value::as_str).ok_or_else(invalid)?;
    let url = parse_url(address)?;
    let path = format!("/cli/{version}/devin-{version}-{triple}.{}", extension(target));
    if url.origin().ascii_serialization() != "https://static.devin.ai" || url.path() != path || !url.query().unwrap_or("").is_empty() {
        return Err(invalid());
    }
    let url = url.to_string();
    let bytes = lookup.download_size(&url).await?;
    Ok(latest(pinned, version, url, Some(ArchiveDigest { algorithm: "sha256", hex: sha256 }), bytes))
}

async fn latest_cursor(target: Target, pinned: RuntimeSpec, lock: &RuntimeLock, lookup: &Lookup<'_>) -> Result<RuntimeSpec> {
    static DATE: OnceLock<Regex> = OnceLock::new();
    static BUILD: OnceLock<Regex> = OnceLock::new();
    let agent = lookup.json(&lock.text("cursor", "registry"), &[]).await?;
    let date = agent
        .get("version")
        .and_then(Value::as_str)
        .filter(|version| pattern(&DATE, r"^[0-9]{4}\.[0-9]{2}\.[0-9]{2}$").is_match(version));
    let entry = agent
        .get("distribution")
        .and_then(Value::as_object)
        .and_then(|distribution| distribution.get("binary"))
        .and_then(Value::as_object)
        .and_then(|binary| binary.get(acp_registry_target(target)))
        .and_then(Value::as_object);
    let distribution = lock.text("cursor", "distribution");
    let executable = lock.artifact_text("cursor", target.as_str(), "executable");
    let url = entry.and_then(|entry| entry.get("archive")).and_then(Value::as_str);
    let prefix = format!("{distribution}/");
    let version = url.and_then(|url| url.strip_prefix(&prefix)).map(|rest| rest.split('/').next().unwrap_or_default().to_owned());
    let command = if target.windows() { format!("./dist-package\\{executable}") } else { format!("./dist-package/{executable}") };
    let shape = || Failure::text("error.provider.cursorReleaseShape");
    let (Some(date), Some(version), Some(url), Some(entry)) = (date, version, url, entry) else {
        return Err(shape());
    };
    let build = pattern(&BUILD, r"^[0-9]{4}\.[0-9]{2}\.[0-9]{2}(?:-[0-9]{2}-[0-9]{2}-[0-9]{2})?-[0-9a-f]{7,40}$");
    if !(build.is_match(&version) && version.starts_with(&format!("{date}-")))
        || url != descriptors::cursor_package_url(lock, &distribution, &version, target)
        || entry.get("cmd").and_then(Value::as_str) != Some(command.as_str())
    {
        return Err(shape());
    }
    let url = url.to_owned();
    let bytes = lookup.download_size(&url).await?;
    Ok(latest(pinned, version, url, None, bytes))
}

/// `BlockedVersions`: the blocked versions of each managed provider.
pub type BlockedVersions = BTreeMap<String, BTreeSet<String>>;

/// `parseBlockedVersions(value)`.
fn parse_blocked_versions(value: &Value) -> Option<BlockedVersions> {
    let object = value.as_object()?;
    if object.get("schemaVersion").and_then(Value::as_f64) != Some(1.0) {
        return None;
    }
    let blocked = object.get("blocked")?.as_object()?;
    let mut out = BlockedVersions::new();
    for provider in crate::providers::MANAGED_RUNTIME_PROVIDERS {
        if let Some(versions) = blocked.get(provider).and_then(Value::as_array) {
            out.insert(provider.to_owned(), versions.iter().filter_map(Value::as_str).map(str::to_owned).collect());
        }
    }
    Some(out)
}

/// `parseList(text)`.
fn parse_list(text: &str) -> Result<BlockedVersions> {
    let value: Value = serde_json::from_str(text).map_err(|error| Failure::named("SyntaxError", error.to_string()))?;
    parse_blocked_versions(&value).ok_or_else(|| Failure::text("error.provider.blockedListShape"))
}

/// `mergeBlockedVersions(first, second)`.
fn merge(first: &BlockedVersions, second: &BlockedVersions) -> BlockedVersions {
    let mut merged = BlockedVersions::new();
    for provider in crate::providers::MANAGED_RUNTIME_PROVIDERS {
        let versions: BTreeSet<String> =
            first.get(provider).into_iter().chain(second.get(provider)).flat_map(|set| set.iter().cloned()).collect();
        if !versions.is_empty() {
            merged.insert(provider.to_owned(), versions);
        }
    }
    merged
}

/// `ProviderBlocklist`: the list in the app, merged with the list next to the app updates.
pub struct Blocklist {
    bundled: BlockedVersions,
    remote: std::sync::Mutex<(BlockedVersions, Option<String>)>,
    remote_url: Box<dyn Fn() -> Option<String> + Send + Sync>,
}

impl Blocklist {
    /// `bundledText`: the list in the app (`provider-runtime-blocklist.json`); `remote_url`: `updateFeed.fileUrl(...)`.
    pub fn new(bundled_text: Option<&str>, remote_url: Box<dyn Fn() -> Option<String> + Send + Sync>) -> Self {
        let bundled = bundled_text.and_then(|text| match parse_list(text) {
            Ok(list) => Some(list),
            Err(_) => {
                tracing::warn!(target: "provider-runtimes", "The list of blocked provider CLI versions in the application could not be read.");
                None
            }
        });
        Self { bundled: bundled.unwrap_or_default(), remote: std::sync::Mutex::default(), remote_url }
    }

    /// `bundled()`.
    pub fn bundled(&self) -> BlockedVersions {
        self.bundled.clone()
    }

    /// `read(fetch)`.
    pub async fn read(&self, http: &HttpClient, cancel: &CancellationToken) -> BlockedVersions {
        let url = (self.remote_url)();
        {
            let mut remote = self.remote.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if url != remote.1 {
                *remote = (BlockedVersions::new(), url.clone());
            }
        }
        let Some(url) = url else { return self.bundled.clone() };
        match read_remote_list(http, cancel, &url).await {
            Ok(list) => {
                self.remote.lock().unwrap_or_else(std::sync::PoisonError::into_inner).0 = list.unwrap_or_default();
            }
            Err(_) => {
                tracing::warn!(target: "provider-runtimes", "The list of blocked provider CLI versions on the update server could not be read.");
            }
        }
        let remote = self.remote.lock().unwrap_or_else(std::sync::PoisonError::into_inner).0.clone();
        merge(&self.bundled, &remote)
    }
}

/// `readRemoteList(fetch, url)`: `None` when the server has no list (404 or 410).
async fn read_remote_list(http: &HttpClient, cancel: &CancellationToken, url: &str) -> Result<Option<BlockedVersions>> {
    match read_update_file(http, cancel, url, REQUEST_TIMEOUT, MAX_LIST_BYTES).await? {
        Some(text) => parse_list(&text).map(Some),
        None => Ok(None),
    }
}

/// The text of a file next to the app updates, at most `limit` characters; `None` when the server has no such file (404
/// or 410).
pub async fn read_update_file(
    http: &HttpClient,
    cancel: &CancellationToken,
    url: &str,
    timeout: Duration,
    limit: usize,
) -> Result<Option<String>> {
    let mut response = http
        .fetch(Request {
            url: url.to_owned(),
            headers: vec![
                ("Accept".into(), "application/json".into()),
                (USER_AGENT.0.into(), USER_AGENT.1.into()),
                ("Cache-Control".into(), "no-cache".into()),
                ("Pragma".into(), "no-cache".into()),
            ],
            timeout: Some(timeout),
            cancel: Some(cancel.clone()),
            manual_redirect: false,
            method: None,
            body: None,
        })
        .await
        .map_err(|error| error.into_failure())?;
    if !response.ok() {
        response.cancel_body();
        if matches!(response.status, 404 | 410) {
            return Ok(None);
        }
        return Err(Failure::text_with("error.provider.releaseCheckHttp", &[("status", response.status.to_string())]));
    }
    let mut bytes = Vec::new();
    loop {
        match response.chunk(None).await {
            Ok(Some(chunk)) => bytes.extend_from_slice(&chunk),
            Ok(None) => break,
            Err(ChunkError::Fetch(error)) => return Err(error.into_failure()),
            Err(ChunkError::Stalled) => return Err(Failure::text("error.provider.downloadStalled")),
        }
        if bytes.len() > limit.saturating_mul(4) {
            response.cancel_body();
            return Err(Failure::text("error.provider.releaseMetadataTooLarge"));
        }
    }
    let text = decode_text(&bytes);
    if text.encode_utf16().count() > limit {
        return Err(Failure::text("error.provider.releaseMetadataTooLarge"));
    }
    Ok(Some(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::mock::{Answer, Server};
    use std::sync::Arc;

    fn release(tag: &str, asset: &str, digest: &str, size: u64) -> String {
        serde_json::json!({ "tag_name": tag, "assets": [{ "name": asset, "digest": digest, "size": size }] }).to_string()
    }

    #[tokio::test]
    async fn github_releases_give_the_newer_spec() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let body = release("rust-v0.999.0", &RuntimeLock::bundled().artifact_text("codex", "linux-x64", "asset"), &digest, 1234);
        let server = Server::start(Arc::new(move |_| Answer::new(200, body.clone()))).await;
        let http = HttpClient::new(Some(server.rewrite()));
        let cancel = CancellationToken::new();
        let lookup = Lookup { http: &http, cancel: &cancel };
        let spec = latest_release("codex", Target::LinuxX64, RuntimeLock::bundled(), &lookup).await.unwrap();
        assert_eq!(spec.version, "0.999.0");
        assert!(spec.latest);
        assert_eq!(spec.download_bytes, 1234);
        assert!(spec.url.ends_with(&format!("/releases/download/rust-v0.999.0/{}", RuntimeLock::bundled().artifact_text("codex", "linux-x64", "asset"))));
        let seen = server.requests();
        assert_eq!(seen[0].path, "/api.github.com/repos/openai/codex/releases/latest");
        assert_eq!(seen[0].header("user-agent"), Some("CodeBot-runtime-installer"));
        assert_eq!(seen[0].header("accept"), Some("application/vnd.github+json"));
    }

    #[tokio::test]
    async fn npm_releases_read_the_integrity_and_size() {
        let integrity = format!("sha512-{}", base64::engine::general_purpose::STANDARD.encode([7u8; 64]));
        let server = Server::start(Arc::new(move |seen| {
            if seen.path.ends_with("/latest") {
                let package = seen.path.trim_start_matches("/registry.npmjs.org/").trim_end_matches("/latest");
                let tarball = format!("https://registry.npmjs.org/{package}/-/cli-9.9.9.tgz");
                return Answer::new(200, serde_json::json!({ "version": "9.9.9", "dist": { "tarball": tarball, "integrity": integrity } }).to_string());
            }
            Answer::new(206, "x").header("content-range", "bytes 0-0/5555")
        }))
        .await;
        let http = HttpClient::new(Some(server.rewrite()));
        let cancel = CancellationToken::new();
        let lookup = Lookup { http: &http, cancel: &cancel };
        let spec = latest_release("cline", Target::DarwinArm64, RuntimeLock::bundled(), &lookup).await.unwrap();
        assert_eq!(spec.version, "9.9.9");
        assert_eq!(spec.download_bytes, 5555);
        assert_eq!(spec.archive_digest.unwrap(), ArchiveDigest { algorithm: "sha512", hex: "07".repeat(64) });
        assert_eq!(server.requests()[1].header("range"), Some("bytes=0-0"));
    }

    #[tokio::test]
    async fn failures_have_the_texts_of_electron() {
        let server = Server::start(Arc::new(|seen| {
            if seen.path.contains("stable") { Answer::new(200, "not a version") } else { Answer::new(503, "") }
        }))
        .await;
        let http = HttpClient::new(Some(server.rewrite()));
        let cancel = CancellationToken::new();
        let lookup = Lookup { http: &http, cancel: &cancel };
        let error = latest_release("grok", Target::LinuxX64, RuntimeLock::bundled(), &lookup).await.unwrap_err();
        assert_eq!(error.message, crate::texts::text("error.provider.grokReleaseVersion"));
        let error = latest_release("pi", Target::LinuxX64, RuntimeLock::bundled(), &lookup).await.unwrap_err();
        assert_eq!(error.message, crate::texts::text_with("error.provider.releaseCheckHttp", &[("status", "503".into())]));
    }

    #[tokio::test]
    async fn the_blocklist_merges_the_remote_list() {
        let server = Server::start(Arc::new(|seen| {
            if seen.path.contains("missing") {
                Answer::new(404, "")
            } else {
                Answer::new(200, r#"{"schemaVersion":1,"blocked":{"codex":["0.1.0"],"other":["1"]}}"#)
            }
        }))
        .await;
        let http = HttpClient::new(Some(server.rewrite()));
        let cancel = CancellationToken::new();
        let bundled = include_str!("../../../provider-runtime-blocklist.json");
        let list = Blocklist::new(Some(bundled), Box::new(|| Some("https://feed/list.json".to_owned())));
        let merged = list.read(&http, &cancel).await;
        assert!(merged["codex"].contains("0.1.0"));
        assert!(merged["opencode"].contains("2.3.0"));
        assert!(!merged.contains_key("claude"));
        let missing = Blocklist::new(Some(bundled), Box::new(|| Some("https://feed/missing.json".to_owned())));
        assert!(!missing.read(&http, &cancel).await.contains_key("codex"));
    }
}
