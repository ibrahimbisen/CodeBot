//! `TeamStore` of `src/main/team-store.ts`: the host identity, members, invitations and sessions of a Team server,
//! kept in one JSON file (`codebot-team-server-v2.json`, version 2) that the TypeScript store reads and writes too.
//!
//! The store is a plain synchronous state machine over a `StoreIo` (a file with atomic writes, or memory for tests and
//! for hosts that keep the file elsewhere). It does not use the db crate: the TypeScript source of truth is this JSON
//! file, not `codebot.db`, and the Rust store must read the file that the TS store wrote (and the other way round).
//! Unknown keys in the file are kept (`extra` maps), so a newer TS build does not lose fields when Rust saves.
//!
//! Ported: initialize (read, migrate a version 1 host file, prune), configure with an owner name and password,
//! identity, identity proof and host signatures (Ed25519, PKCS#8 / SPKI PEM like `node:crypto`), enabled on launch,
//! server name and appearance, members, invitations (single use, permanent, email bound), join with an invitation,
//! sign in (scrypt, same parameters as `crypto.scrypt`), sessions, remote (WebRTC) sessions, password change,
//! member role and disabled flag, member removal, session and invitation revocation.
//!
//! Not ported yet (they need the central account service types or files next to the store): `activateAccount`,
//! `configureWithAccount`, `acceptInviteWithAccount`, `loginWithAccount`, `syncRemoteDirectory`, `transferOwnership`,
//! `syncAccount`, host key rotation, the server logo files, and the import of the version 1 file
//! (`codebot-team-server-v1.json`). The TS store stays the owner of those until they are ported.
//!
//! Difference from TS: when the file write fails, every operation puts the in-memory state back (TS did that only for
//! `configure`, `activateAccount` and `transferOwnership`), so the memory never runs ahead of the disk.

use std::collections::HashMap;
use std::io::Write;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

use crate::auth::{AuthenticatedSession, SessionStore, TeamMember, TeamRole, hash_token, safe_text_equal};
use crate::js::js_trim;

mod account;
mod legacy;

pub use account::{
    AvatarImage, CentralUser, LogoFile, MemberAccount, RemoteDirectoryMember, avatar_file_extension,
    host_key_handover_statement, is_avatar_color, is_valid_avatar_image, normalize_avatar_url, normalize_name,
};

pub const TEAM_STORE_FILE: &str = "codebot-team-server-v2.json";
/// `LEGACY_TEAM_STORE_FILE`: the version 1 file that `initialize` imports.
pub const LEGACY_TEAM_STORE_FILE: &str = "codebot-team-server-v1.json";
const INVITE_TTL_MS: i64 = 24 * 60 * 60 * 1_000;
const SESSION_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1_000;
/// `PERMANENT_INVITE_EXPIRES_AT_MS`: the largest JavaScript time value.
pub const PERMANENT_INVITE_EXPIRES_AT_MS: i64 = 8_640_000_000_000_000;
pub const PERMANENT_INVITE_EXPIRES_AT: &str = "+275760-09-13T00:00:00.000Z";
/// The unknown field of a host that says that its owner turned "Publish this server" off by hand.
const PUBLISH_TURNED_OFF_KEY: &str = "publishTurnedOff";
const PUBLISH_CHOICE_KEPT_KEY: &str = "publishChoiceKept";

/// The unknown fields of a host that this release makes: its publish choice needs no check of an older release.
pub(crate) fn new_host_extra() -> Map<String, Value> {
    Map::from_iter([(PUBLISH_CHOICE_KEPT_KEY.to_string(), Value::Bool(true))])
}
const SERVER_NAME_MIN: usize = 6;
const SERVER_NAME_MAX: usize = 32;
const TEAM_HOST_SLUG_MAX_LENGTH: usize = 44;
const TEAM_MEMBERS: usize = 100;
const DEFAULT_TEAM_MEMBER_LIMIT: usize = 3;
const ACTIVE_INVITES: usize = 100;
const MAX_PERMANENT_INVITES: usize = 5;
const SESSIONS_PER_MEMBER: usize = 10;
const EMAIL_LIMIT: usize = 254;
const HOSTNAME_LIMIT: usize = 253;

pub const MSG_ALREADY_CONFIGURED: &str = "The team server is already configured.";
pub const MSG_NOT_CONFIGURED: &str = "The team server is not configured.";
pub const MSG_HOST_NOT_CONFIGURED: &str = "The team host is not configured.";
pub const MSG_SERVER_NOT_ACTIVE: &str = "This server is no longer the active one for the signed-in account.";
pub const MSG_INVITE_INVALID: &str = "The invitation is invalid or expired.";
pub const MSG_PERMANENT_INVITE_EMAIL: &str = "A permanent invitation link cannot have an email address.";
pub const MSG_USERNAME_TAKEN: &str = "This username is already in use.";
pub const MSG_INVITE_REQUIRES_ACCOUNT: &str = "This invitation requires a verified CodeBot account.";
pub const MSG_LOGIN_INCORRECT: &str = "The username or password is incorrect.";
pub const MSG_CURRENT_PASSWORD_INCORRECT: &str = "The current password is incorrect.";
pub const MSG_MEMBER_NOT_FOUND: &str = "Team member not found.";
pub const MSG_OWNER_CANNOT_CHANGE: &str = "The owner account cannot be changed.";
pub const MSG_OWNER_CANNOT_REMOVE: &str = "The owner account cannot be removed.";
pub const MSG_FILE_UNREADABLE: &str = "This computer's team server file could not be read. Move it aside before configuring a server, so it is not overwritten.";
pub const MSG_EMAIL_INVALID: &str = "Enter a valid email address.";
pub const MSG_SERVER_NAME_HOSTNAME: &str = "Server name must produce a valid public hostname.";
pub const MSG_USERNAME_INVALID: &str = "Username must contain 3 to 32 letters, numbers, dots, dashes, or underscores.";
pub const MSG_PASSWORD_LENGTH: &str = "Password must contain 12 to 256 characters.";
pub const MSG_INVALID_INVITE_ROLE: &str = "Invalid invite role.";
pub const MSG_INVALID_ROLE: &str = "Invalid role.";

/// The text of a failure. Operations answer with the English text of the TS error, the host shows it as is.
/// [`StoreError::kind`] tells which error TypeScript throws for it (the app's error reference depends on it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreError(pub String, StoreErrorKind);

/// The TypeScript error behind a [`StoreError`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreErrorKind {
    /// `TeamStoreError` (and the plain `Error`s of the store's checks).
    Team,
    /// A Node file system error with its `code` (`EACCES`, `ENOSPC`, ...).
    Io(&'static str),
    /// A `TypeError` (`new URL(text)` of a text that is not a URL).
    Type,
}

impl StoreError {
    fn new(text: impl Into<String>) -> Self {
        Self(text.into(), StoreErrorKind::Team)
    }

    /// A failed file read or write, with Node's code and text (`EACCES: permission denied`).
    pub fn io(error: &std::io::Error) -> Self {
        let (code, description) = node_errno(error);
        Self(format!("{code}: {description}"), StoreErrorKind::Io(code))
    }

    fn type_error(text: impl Into<String>) -> Self {
        Self(text.into(), StoreErrorKind::Type)
    }

    pub fn kind(&self) -> StoreErrorKind {
        self.1
    }
}

/// The Node error code and description (libuv texts) of an I/O error.
pub fn node_errno(error: &std::io::Error) -> (&'static str, &'static str) {
    use std::io::ErrorKind;
    match error.kind() {
        ErrorKind::NotFound => ("ENOENT", "no such file or directory"),
        ErrorKind::PermissionDenied => ("EACCES", "permission denied"),
        ErrorKind::AlreadyExists => ("EEXIST", "file already exists"),
        ErrorKind::IsADirectory => ("EISDIR", "illegal operation on a directory"),
        ErrorKind::NotADirectory => ("ENOTDIR", "not a directory"),
        ErrorKind::StorageFull => ("ENOSPC", "no space left on device"),
        ErrorKind::ReadOnlyFilesystem => ("EROFS", "read-only file system"),
        ErrorKind::ResourceBusy => ("EBUSY", "resource busy or locked"),
        _ => ("EIO", "i/o error"),
    }
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StoreError {}

pub type Result<T> = std::result::Result<T, StoreError>;

// ----------------------------------------------------------------------------------------------------------- file

/// Where the JSON text lives.
pub trait StoreIo: Send {
    /// The file text, `None` when there is no file.
    fn read(&self) -> std::io::Result<Option<String>>;
    /// Replace the file in one step (a reader never sees half a file).
    fn write(&self, content: &str) -> std::io::Result<()>;
    /// `setAsideDamagedFile`: move an empty or damaged file out of the way.
    fn set_aside(&self);
    /// How messages name the file (`parseStoredJson(this.#path, ...)` puts the path in "cannot read {path}").
    fn describe(&self) -> String {
        "the team server file".to_string()
    }
}

/// The store file on disk. Writes go to a temporary file (mode 0600, flushed) that is renamed over the target.
pub struct DiskIo {
    path: PathBuf,
}

impl DiskIo {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
}

impl StoreIo for DiskIo {
    fn read(&self) -> std::io::Result<Option<String>> {
        // `readFile(path, "utf8")`: bytes that are not UTF-8 become U+FFFD instead of failing the read.
        match std::fs::read(&self.path) {
            Ok(bytes) => Ok(Some(match String::from_utf8(bytes) {
                Ok(text) => text,
                Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
            })),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn describe(&self) -> String {
        self.path.display().to_string()
    }

    fn write(&self, content: &str) -> std::io::Result<()> {
        write_file_atomically(&self.path, content.as_bytes())
    }

    fn set_aside(&self) {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis())
            .unwrap_or(0);
        let mut target = self.path.clone().into_os_string();
        target.push(format!(".corrupt-{stamp}"));
        let _ = std::fs::rename(&self.path, target);
    }
}

/// `writeFileAtomically`: temporary file next to the target, flush to disk, rename. On Windows a held target
/// (`EPERM`, `EACCES`, `EBUSY`) is retried after 10, 50, 100, 250 and 500 ms, then the file is written in place.
pub fn write_file_atomically(path: &Path, content: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        // `mkdir(dirname(path), { recursive: true, mode: 0o700 })`: the file holds the host's private key.
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dir)?;
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let temporary = PathBuf::from(temporary);
    let outcome = (|| {
        write_and_flush(&temporary, content)?;
        let mut attempt = 0;
        loop {
            match std::fs::rename(&temporary, path) {
                Ok(()) => return Ok(()),
                Err(error) if cfg!(windows) && is_held_target(&error) => {
                    let Some(wait) = [10u64, 50, 100, 250, 500].get(attempt).copied() else {
                        return write_and_flush(path, content);
                    };
                    std::thread::sleep(std::time::Duration::from_millis(wait));
                    attempt += 1;
                }
                Err(error) => return Err(error),
            }
        }
    })();
    if outcome.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    outcome
}

fn is_held_target(error: &std::io::Error) -> bool {
    matches!(error.kind(), std::io::ErrorKind::PermissionDenied) || error.raw_os_error() == Some(32)
}

fn write_and_flush(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(content)?;
    file.sync_all()
}

/// The file in memory. Clones share the text, so a test can read what the store wrote.
#[derive(Clone, Default)]
pub struct MemoryIo {
    text: Arc<Mutex<Option<String>>>,
    fail_writes: Arc<std::sync::atomic::AtomicBool>,
}

impl MemoryIo {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_text(text: &str) -> Self {
        let io = Self::default();
        *io.lock() = Some(text.to_string());
        io
    }

    pub fn text(&self) -> Option<String> {
        self.lock().clone()
    }

    pub fn fail_writes(&self, fail: bool) {
        self.fail_writes.store(fail, std::sync::atomic::Ordering::SeqCst);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.text.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl StoreIo for MemoryIo {
    fn read(&self) -> std::io::Result<Option<String>> {
        Ok(self.text())
    }

    fn write(&self, content: &str) -> std::io::Result<()> {
        if self.fail_writes.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::new(std::io::ErrorKind::StorageFull, "disk full"));
        }
        *self.lock() = Some(content.to_string());
        Ok(())
    }

    fn set_aside(&self) {
        *self.lock() = None;
    }
}

// -------------------------------------------------------------------------------------------------- stored shapes

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredMember {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub avatar_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_color: Option<Value>,
    pub role: TeamRole,
    #[serde(default)]
    pub disabled: bool,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_salt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_hash: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredInvite {
    pub id: String,
    pub token_hash: String,
    pub role: TeamRole,
    pub expires_at: String,
    #[serde(default)]
    pub used_at: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permanent: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_count: Option<u64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredSession {
    pub id: String,
    pub member_id: String,
    pub token_hash: String,
    pub expires_at: String,
    pub created_at: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredTeam {
    pub version: u8,
    pub server_id: String,
    pub server_name: String,
    #[serde(default)]
    pub enabled_on_launch: bool,
    pub public_key: String,
    pub private_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_logo: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_appearance: Option<Value>,
    pub members: Vec<StoredMember>,
    pub invites: Vec<StoredInvite>,
    pub sessions: Vec<StoredSession>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_key_rotation: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredTeamFile {
    pub version: u8,
    #[serde(default)]
    pub active_account_id: Option<String>,
    pub hosts: Vec<StoredTeam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_import: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_hosts: Option<Vec<StoredTeam>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl StoredTeamFile {
    fn empty() -> Self {
        Self {
            version: 2,
            active_account_id: None,
            hosts: Vec::new(),
            legacy_import: None,
            replaced_hosts: None,
            extra: Map::new(),
        }
    }
}

fn owner_of(host: &StoredTeam) -> Option<&StoredMember> {
    host.members.iter().find(|member| member.role == TeamRole::Owner)
}

fn owner_account_id(host: &StoredTeam) -> Option<&str> {
    owner_of(host).and_then(|owner| owner.account_id.as_deref())
}

// ------------------------------------------------------------------------------------------------- public shapes

/// `TeamMemberSummary`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemberSummary {
    pub id: String,
    pub username: String,
    pub email: Option<String>,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_color: Option<String>,
    pub role: TeamRole,
    pub created_at: String,
    pub disabled: bool,
}

impl MemberSummary {
    fn auth_member(&self) -> TeamMember {
        TeamMember {
            id: self.id.clone(),
            username: self.username.clone(),
            name: self.name.clone(),
            role: self.role,
            disabled: self.disabled,
        }
    }
}

/// `TeamIdentity`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamIdentity {
    pub server_id: String,
    pub server_name: String,
    pub fingerprint: String,
    pub public_key: String,
    pub enabled_on_launch: bool,
    pub logo_version: Option<String>,
    pub appearance: Option<Value>,
}

/// `getIdentityProof`: the identity plus the challenge and its Ed25519 signature.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityProof {
    #[serde(flatten)]
    pub identity: TeamIdentity,
    pub challenge: String,
    pub signature: String,
}

/// `CreatedInvite`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedInvite {
    pub id: String,
    pub role: TeamRole,
    pub token: String,
    pub expires_at: String,
    pub email: Option<String>,
    pub permanent: bool,
    pub use_count: u64,
}

/// `TeamInviteSummary`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InviteSummary {
    pub id: String,
    pub role: TeamRole,
    pub expires_at: String,
    pub used_at: Option<String>,
    pub email: Option<String>,
    pub permanent: bool,
    pub use_count: u64,
}

/// `TeamInvitePreview`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InvitePreview {
    pub role: TeamRole,
    pub expires_at: String,
    pub email_bound: bool,
    pub permanent: bool,
}

/// `TeamSessionSummary`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub id: String,
    pub member_id: String,
    pub username: String,
    pub created_at: String,
    pub expires_at: String,
}

/// `AuthenticatedMember`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthenticatedMember {
    pub member: MemberSummary,
    pub session_token: String,
    pub session_expires_at: String,
}

/// The answer of `authenticateSession`.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionInfo {
    pub member: MemberSummary,
    pub session_id: String,
    pub session_expires_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionLife {
    pub expires_at: i64,
    pub stored: bool,
}

/// A WebRTC peer's session: lives in memory only.
#[derive(Debug, Clone)]
struct RemoteSession {
    member: MemberSummary,
    session_id: String,
    created_at: String,
    session_expires_at: String,
    /// The order the sessions were opened in: TS keeps them in a `Map`, and its lists follow that order.
    sequence: u64,
}

/// A remote session of the TS store, as `remoteSessionSnapshot()` gives it (no token).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteSessionSeed {
    pub session_id: String,
    pub member: MemberSummary,
    pub created_at: String,
    pub session_expires_at: String,
}

/// Input of `openRemoteSession`.
#[derive(Debug, Clone)]
pub struct RemoteSessionInput {
    pub session_id: String,
    pub membership_id: String,
    pub user_id: String,
    pub role: TeamRole,
    /// Epoch ms; the default is 30 days from now.
    pub expires_at: Option<i64>,
}

// ----------------------------------------------------------------------------------------------------- time, text

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// `new Date(ms).toISOString()`, including the `+YYYYYY` form of years above 9999.
pub fn iso_from_ms(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let of_day = ms.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    let year_text = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else if year < 0 {
        format!("-{:06}", -year)
    } else {
        format!("+{year:06}")
    };
    format!(
        "{year_text}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3_600_000,
        of_day / 60_000 % 60,
        of_day / 1_000 % 60,
        of_day % 1_000
    )
}

/// `Date.parse` as whole milliseconds; `None` for NaN.
fn date_ms(text: &str) -> Option<i64> {
    crate::jsdate::parse(text).map(|ms| ms as i64)
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `slugifyTeamServerName`.
pub fn slugify_server_name(value: &str) -> String {
    let folded: String =
        value.nfkd().filter(|c| !('\u{300}'..='\u{36f}').contains(c)).collect::<String>().to_lowercase();
    let mut slug = String::new();
    let mut pending_dash = false;
    for c in folded.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if pending_dash && !slug.is_empty() {
                slug.push('-');
            }
            pending_dash = false;
            slug.push(c);
        } else {
            pending_dash = true;
        }
    }
    slug.truncate(TEAM_HOST_SLUG_MAX_LENGTH);
    slug.trim_end_matches('-').to_string()
}

/// `validateServerName`.
pub fn validate_server_name(value: &str) -> Result<()> {
    let normalized = js_trim(value);
    let length = utf16_len(normalized);
    if !(SERVER_NAME_MIN..=SERVER_NAME_MAX).contains(&length) {
        return Err(StoreError::new(format!(
            "Server name must contain {SERVER_NAME_MIN} to {SERVER_NAME_MAX} characters."
        )));
    }
    if slugify_server_name(normalized).len() < SERVER_NAME_MIN {
        return Err(StoreError::new(MSG_SERVER_NAME_HOSTNAME));
    }
    Ok(())
}

/// `validateUsername`: `^[a-zA-Z0-9][a-zA-Z0-9._-]{2,31}$` on the trimmed text.
pub fn validate_username(value: &str) -> Result<()> {
    let text = js_trim(value);
    let mut chars = text.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
    let rest: Vec<char> = chars.collect();
    let rest_ok = (2..=31).contains(&rest.len())
        && rest.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if first_ok && rest_ok { Ok(()) } else { Err(StoreError::new(MSG_USERNAME_INVALID)) }
}

/// `validatePassword`: 12 to 256 UTF-16 units.
pub fn validate_password(value: &str) -> Result<()> {
    let length = utf16_len(value);
    if (12..=256).contains(&length) { Ok(()) } else { Err(StoreError::new(MSG_PASSWORD_LENGTH)) }
}

fn is_email_local_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || ".!#$%&'*+/=?^_`{|}~-".contains(c)
}

/// `isValidHostname(value, true)`.
fn is_valid_hostname(value: &str) -> bool {
    if value.is_empty() || utf16_len(value) > HOSTNAME_LIMIT || !value.contains('.') {
        return false;
    }
    value.split('.').all(|label| {
        let bytes = label.as_bytes();
        !bytes.is_empty()
            && bytes.len() <= 63
            && label.is_ascii()
            && bytes[0].is_ascii_alphanumeric()
            && bytes[bytes.len() - 1].is_ascii_alphanumeric()
            && bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-')
    })
}

/// `normalizeEmailAddress`: trimmed, lower case, one `@`, a local part of at most 64 characters, a host name with a dot.
pub fn normalize_email_address(value: &str) -> Option<String> {
    let normalized = js_trim(value).to_lowercase();
    let mut parts = normalized.split('@');
    let (local, domain) = (parts.next()?, parts.next()?);
    if parts.next().is_some()
        || utf16_len(&normalized) > EMAIL_LIMIT
        || local.is_empty()
        || utf16_len(local) > 64
        || !local.chars().all(is_email_local_char)
        || !is_valid_hostname(domain)
    {
        return None;
    }
    Some(normalized)
}

fn normalize_email(value: &str) -> Result<String> {
    normalize_email_address(value).ok_or_else(|| StoreError::new(MSG_EMAIL_INVALID))
}

// ------------------------------------------------------------------------------------------------------ crypto

const PKCS8_ED25519_PREFIX: [u8; 16] =
    [0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];
const SPKI_ED25519_PREFIX: [u8; 12] = [0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];

fn pem(label: &str, der: &[u8]) -> String {
    let body = STANDARD.encode(der);
    let mut text = format!("-----BEGIN {label}-----\n");
    for chunk in body.as_bytes().chunks(64) {
        text.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        text.push('\n');
    }
    text.push_str(&format!("-----END {label}-----\n"));
    text
}

fn pem_der(text: &str) -> Option<Vec<u8>> {
    let body: String = text.lines().filter(|line| !line.starts_with("-----")).collect();
    STANDARD.decode(body.trim()).ok()
}

/// `generateKeyPairSync("ed25519", { spki pem, pkcs8 pem })`: (public key PEM, private key PEM).
pub fn generate_key_pair() -> Result<(String, String)> {
    let mut seed = [0u8; 32];
    SystemRandom::new().fill(&mut seed).map_err(|_| StoreError::new("Could not create a random key."))?;
    let pair =
        Ed25519KeyPair::from_seed_unchecked(&seed).map_err(|_| StoreError::new("Could not create the host key."))?;
    let mut spki = SPKI_ED25519_PREFIX.to_vec();
    spki.extend_from_slice(pair.public_key().as_ref());
    let mut pkcs8 = PKCS8_ED25519_PREFIX.to_vec();
    pkcs8.extend_from_slice(&seed);
    Ok((pem("PUBLIC KEY", &spki), pem("PRIVATE KEY", &pkcs8)))
}

/// `sign(null, Buffer.from(message), privateKey).toString("base64url")`.
pub fn sign_message(private_key_pem: &str, message: &str) -> Result<String> {
    let der = pem_der(private_key_pem).ok_or_else(|| StoreError::new("The host key is damaged."))?;
    let pair = if der.len() == 48 && der[..16] == PKCS8_ED25519_PREFIX {
        Ed25519KeyPair::from_seed_unchecked(&der[16..])
    } else {
        Ed25519KeyPair::from_pkcs8_maybe_unchecked(&der)
    }
    .map_err(|_| StoreError::new("The host key is damaged."))?;
    Ok(URL_SAFE_NO_PAD.encode(pair.sign(message.as_bytes()).as_ref()))
}

/// `fingerprint`: base64url SHA-256 of the public key PEM text.
pub fn fingerprint(public_key: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(public_key.as_bytes()))
}

fn random_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    SystemRandom::new().fill(&mut bytes).map_err(|_| StoreError::new("Could not create a random token."))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn scrypt_bytes(password: &str, salt: &str) -> Result<Vec<u8>> {
    // `crypto.scrypt(password, salt, 64)`: N = 16384, r = 8, p = 1; the salt is the UTF-8 text.
    let params = scrypt::Params::new(14, 8, 1, 64).map_err(|_| StoreError::new("Password hashing failed."))?;
    let mut out = vec![0u8; 64];
    scrypt::scrypt(password.as_bytes(), salt.as_bytes(), &params, &mut out)
        .map_err(|_| StoreError::new("Password hashing failed."))?;
    Ok(out)
}

/// `hashPasswordEffect`: a random 16 byte salt (base64url) and the scrypt hash (base64url).
pub fn hash_password(password: &str) -> Result<(String, String)> {
    let mut salt_bytes = [0u8; 16];
    SystemRandom::new().fill(&mut salt_bytes).map_err(|_| StoreError::new("Could not create a random salt."))?;
    let salt = URL_SAFE_NO_PAD.encode(salt_bytes);
    let hash = URL_SAFE_NO_PAD.encode(scrypt_bytes(password, &salt)?);
    Ok((salt, hash))
}

/// `verifyPasswordEffect`.
pub fn verify_password(password: &str, salt: Option<&str>, hash: Option<&str>) -> bool {
    let (Some(salt), Some(hash)) = (salt.filter(|s| !s.is_empty()), hash.filter(|s| !s.is_empty())) else {
        return false;
    };
    let Ok(candidate) = scrypt_bytes(password, salt) else { return false };
    let Ok(expected) = URL_SAFE_NO_PAD.decode(hash) else { return false };
    candidate.len() == expected.len()
        && bool::from(subtle::ConstantTimeEq::ct_eq(candidate.as_slice(), expected.as_slice()))
}

// ------------------------------------------------------------------------------------------------------- store

type Clock = Box<dyn Fn() -> i64 + Send + Sync>;

/// A file that was neither a version 2 file nor a version 1 host: kept as is, never overwritten.
#[allow(clippy::large_enum_variant)]
enum Loaded {
    Missing,
    File(StoredTeamFile),
    Single(StoredTeam),
    Unreadable,
}

pub struct TeamStore {
    io: Box<dyn StoreIo>,
    clock: Clock,
    file: StoredTeamFile,
    /// Index of the active host in `file.hosts` (`#state`).
    state: Option<usize>,
    remote_sessions: HashMap<String, RemoteSession>,
    remote_sequence: u64,
    unreadable_file: bool,
    read_only: bool,
    /// The logo folder and the version 1 file (`TeamStore(path, legacyPath)`); empty for a store without files.
    assets: Assets,
}

/// The files next to the store file: `<file>.assets/logo` and the version 1 file with its own logo folder.
#[derive(Default)]
struct Assets {
    logo_root: Option<PathBuf>,
    legacy: Option<legacy::Legacy>,
}

/// `join(dirname(path), `${basename(path)}.assets`, "logo")`.
fn logo_root_of(path: &Path) -> PathBuf {
    let mut assets = path.file_name().map(std::ffi::OsStr::to_os_string).unwrap_or_default();
    assets.push(".assets");
    path.parent().unwrap_or(Path::new("")).join(assets).join("logo")
}

fn parse_loaded(path_hint: &str, text: &str) -> Result<Loaded> {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    let value: Value = serde_json::from_str(body)
        .map_err(|_| StoreError::new(format!("CodeBot cannot read {path_hint}. The file is damaged.")))?;
    let version = value.get("version").and_then(Value::as_i64);
    if version == Some(2) {
        if let Ok(file) = serde_json::from_value::<StoredTeamFile>(value) {
            return Ok(Loaded::File(file));
        }
        return Ok(Loaded::Unreadable);
    }
    if version == Some(1)
        && let Ok(team) = serde_json::from_value::<StoredTeam>(value)
    {
        return Ok(Loaded::Single(team));
    }
    Ok(Loaded::Unreadable)
}

impl TeamStore {
    pub fn new(io: impl StoreIo + 'static, clock: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        Self {
            io: Box::new(io),
            clock: Box::new(clock),
            file: StoredTeamFile::empty(),
            state: None,
            remote_sessions: HashMap::new(),
            remote_sequence: 0,
            unreadable_file: false,
            read_only: false,
            assets: Assets::default(),
        }
    }

    /// A store on the file at `path`, with the system clock.
    pub fn open(path: impl Into<PathBuf>) -> Self {
        Self::new(DiskIo::new(path), crate::store::system_clock)
    }

    /// The store of the app (`new TeamStore(path, legacyPath)`): the file at `path`, its logo folder, and the import of
    /// the version 1 file at `legacy_path` when `initialize` runs.
    pub fn open_app(path: impl Into<PathBuf>, legacy_path: Option<PathBuf>) -> Self {
        let path = path.into();
        let mut store = Self::open(path.clone());
        store.assets.logo_root = Some(logo_root_of(&path));
        store.assets.legacy = legacy_path.map(|legacy_path| legacy::Legacy {
            logo_root: Some(logo_root_of(&legacy_path)),
            io: Box::new(DiskIo::new(legacy_path)),
        });
        store
    }

    /// The same with another logo folder and version 1 file (tests, and hosts that keep the file elsewhere).
    pub fn with_assets(mut self, logo_root: Option<PathBuf>, legacy: Option<(Box<dyn StoreIo>, Option<PathBuf>)>) -> Self {
        self.assets.logo_root = logo_root;
        self.assets.legacy = legacy.map(|(io, logo_root)| legacy::Legacy { io, logo_root });
        self
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }

    fn now_iso(&self) -> String {
        iso_from_ms(self.now())
    }

    fn find_active(&self) -> Option<usize> {
        let account = self.file.active_account_id.as_deref();
        self.file.hosts.iter().position(|host| owner_account_id(host) == account)
    }

    fn host(&self) -> Result<&StoredTeam> {
        self.state.and_then(|index| self.file.hosts.get(index)).ok_or_else(|| StoreError::new(MSG_NOT_CONFIGURED))
    }

    fn host_mut(&mut self) -> Result<&mut StoredTeam> {
        let index = self.state.ok_or_else(|| StoreError::new(MSG_NOT_CONFIGURED))?;
        self.file.hosts.get_mut(index).ok_or_else(|| StoreError::new(MSG_NOT_CONFIGURED))
    }

    /// `loadReadOnly`: read the file for a reader that never writes (a second process). Problems leave the store empty.
    pub fn load_read_only(&mut self) {
        self.read_only = true;
        let Ok(Some(text)) = self.io.read() else { return };
        if is_empty_stored_file(&text) {
            return;
        }
        let Ok(Loaded::File(file)) = parse_loaded(&self.io.describe(), &text) else { return };
        self.file = file;
        self.state = self.find_active();
    }

    fn read_loaded(&self) -> Result<Loaded> {
        match self.io.read().map_err(|error| StoreError::io(&error))? {
            None => Ok(Loaded::Missing),
            Some(text) if is_empty_stored_file(&text) => {
                self.io.set_aside();
                Ok(Loaded::Missing)
            }
            Some(text) => parse_loaded(&self.io.describe(), &text),
        }
    }

    /// `initialize`: read the file, migrate a single host file to version 2, pick the active host, drop what expired.
    pub fn initialize(&mut self) -> Result<()> {
        let mut migrated = false;
        let loaded = self.read_loaded().inspect_err(|_| self.unreadable_file = true)?;
        let found = !matches!(loaded, Loaded::Missing);
        match loaded {
            Loaded::Missing => {}
            Loaded::File(file) => self.file = file,
            Loaded::Single(team) => {
                self.file = StoredTeamFile {
                    version: 2,
                    active_account_id: owner_account_id(&team).map(str::to_string),
                    hosts: vec![team],
                    ..StoredTeamFile::empty()
                };
                migrated = true;
            }
            Loaded::Unreadable => self.unreadable_file = true,
        }
        migrated |= self.import_legacy(found)?;
        self.state = self.find_active();
        if migrated {
            self.persist_file()?;
        }
        if self.state.is_some() {
            self.drop_expired();
            self.persist_file()?;
        }
        Ok(())
    }

    /// The version 1 file of `initialize`: imported into an empty store, merged with the host it was imported into
    /// when it changed since (`reconcileHost`), or kept aside (`replacedHosts`). True when the file changed.
    fn import_legacy(&mut self, found: bool) -> Result<bool> {
        let record = match (&self.assets.legacy, self.unreadable_file) {
            (Some(legacy), false) => legacy::read_record(legacy)?,
            _ => None,
        };
        let mut migrated = false;
        if let Some((record, fingerprint)) = record {
            let host: Option<StoredTeam> = serde_json::from_value(record.clone()).ok();
            let import = json_import(&fingerprint, &record);
            if !found {
                if let Some(host) = host {
                    self.file = StoredTeamFile {
                        version: 2,
                        active_account_id: owner_account_id(&host).map(str::to_string),
                        hosts: vec![host],
                        legacy_import: Some(import),
                        ..StoredTeamFile::empty()
                    };
                    migrated = true;
                }
            } else if self.file.legacy_import.as_ref().and_then(|i| i.get("fingerprint")).and_then(Value::as_str)
                != Some(fingerprint.as_str())
                && let Some(host) = host
            {
                let baseline = self.file.legacy_import.as_ref().and_then(|import| import.get("record")).cloned();
                let index = self.file.hosts.iter().position(|mine| mine.server_id == host.server_id);
                let same_server = baseline
                    .as_ref()
                    .and_then(|baseline| baseline.get("serverId"))
                    .and_then(Value::as_str)
                    .is_some_and(|id| id == host.server_id);
                match (index, baseline) {
                    (Some(index), Some(baseline)) if same_server => {
                        let mine = legacy::host_value(&self.file.hosts[index]);
                        let merged = legacy::reconcile_host(&baseline, &mine, &record);
                        if let Ok(merged) = serde_json::from_value(merged) {
                            self.file.hosts[index] = merged;
                        }
                    }
                    (Some(_), _) => self.file.replaced_hosts = Some(vec![host]),
                    (None, _) => self.file.hosts.push(host),
                }
                self.file.legacy_import = Some(import);
                migrated = true;
            }
        }
        let imported = self.file.legacy_import.as_ref().and_then(|i| i.pointer("/record/serverId")).and_then(Value::as_str);
        if let Some(host) = imported.and_then(|id| self.file.hosts.iter().find(|host| host.server_id == id)) {
            let legacy_root = self.assets.legacy.as_ref().and_then(|legacy| legacy.logo_root.as_deref());
            legacy::adopt_logo(host, legacy_root, self.assets.logo_root.as_deref())?;
        }
        Ok(migrated)
    }

    fn drop_expired(&mut self) {
        let now = self.now();
        let Some(host) = self.state.and_then(|index| self.file.hosts.get_mut(index)) else { return };
        host.sessions.retain(|session| date_ms(&session.expires_at).is_some_and(|at| at > now));
        host.invites
            .retain(|invite| invite.used_at.is_some() || date_ms(&invite.expires_at).is_some_and(|at| at > now));
    }

    fn persist_file(&mut self) -> Result<()> {
        if self.unreadable_file || self.read_only {
            return Err(StoreError::new(MSG_FILE_UNREADABLE));
        }
        let text =
            format!("{}\n", serde_json::to_string(&self.file).map_err(|error| StoreError::new(error.to_string()))?);
        self.io.write(&text).map_err(|error| StoreError::io(&error))
    }

    /// Run a change; when the write fails the file state goes back to what it was.
    fn commit<T>(&mut self, change: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let before = (self.file.clone(), self.state);
        let result = change(self);
        let result = result.and_then(|value| self.persist_file().map(|()| value));
        if result.is_err() {
            (self.file, self.state) = before;
        }
        result
    }

    // ------------------------------------------------------------------------------------------------ identity

    pub fn configured(&self) -> bool {
        self.state.is_some()
    }

    pub fn identity(&self) -> Option<TeamIdentity> {
        self.host().ok().map(identity_of)
    }

    pub fn owner_email(&self) -> Option<String> {
        self.host().ok().and_then(owner_of).and_then(|owner| owner.email.clone())
    }

    /// The active host as a file of its own that holds its identity and its owner, and nothing else: no other member,
    /// no invitation, no session, no password. For the helper that serves this computer before anybody signs in.
    pub fn owner_only_file(&self) -> Option<StoredTeamFile> {
        let host = self.host().ok()?;
        let mut owner = owner_of(host)?.clone();
        let account_id = owner.account_id.clone()?;
        owner.password_salt = None;
        owner.password_hash = None;
        owner.extra = Map::new();
        let team = StoredTeam {
            version: host.version,
            server_id: host.server_id.clone(),
            server_name: host.server_name.clone(),
            enabled_on_launch: false,
            public_key: host.public_key.clone(),
            private_key: host.private_key.clone(),
            server_logo: None,
            server_appearance: None,
            members: vec![owner],
            invites: Vec::new(),
            sessions: Vec::new(),
            pending_key_rotation: None,
            extra: Map::new(),
        };
        Some(StoredTeamFile { active_account_id: Some(account_id), hosts: vec![team], ..StoredTeamFile::empty() })
    }

    pub fn owner_member_id(&self) -> Option<String> {
        self.host().ok().and_then(owner_of).map(|owner| owner.id.clone())
    }

    /// `getIdentityProof`: `None` for a bad challenge (`/^[A-Za-z0-9_-]{16,128}$/`) or without a host.
    pub fn identity_proof(&self, challenge: &str) -> Option<IdentityProof> {
        let host = self.host().ok()?;
        let ok = (16..=128).contains(&challenge.len())
            && challenge.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !ok {
            return None;
        }
        let signature = sign_message(&host.private_key, challenge).ok()?;
        Some(IdentityProof { identity: identity_of(host), challenge: challenge.to_string(), signature })
    }

    /// `signRemoteAuthentication`.
    pub fn sign_remote_authentication(&self, transcript: &str) -> Result<String> {
        let host = self
            .state
            .and_then(|index| self.file.hosts.get(index))
            .ok_or_else(|| StoreError::new(MSG_HOST_NOT_CONFIGURED))?;
        sign_message(&host.private_key, transcript)
    }

    /// `configure`: the first host of this computer, with its owner.
    pub fn configure(&mut self, server_name: &str, username: &str, password: &str) -> Result<TeamIdentity> {
        if self.state.is_some() {
            return Err(StoreError::new(MSG_ALREADY_CONFIGURED));
        }
        validate_server_name(server_name)?;
        validate_username(username)?;
        validate_password(password)?;
        let (public_key, private_key) = generate_key_pair()?;
        let (salt, hash) = hash_password(password)?;
        let created_at = self.now_iso();
        let host = StoredTeam {
            version: 1,
            server_id: uuid::Uuid::new_v4().to_string(),
            server_name: js_trim(server_name).to_string(),
            enabled_on_launch: false,
            public_key,
            private_key,
            server_logo: None,
            server_appearance: None,
            members: vec![StoredMember {
                id: uuid::Uuid::new_v4().to_string(),
                username: js_trim(username).to_lowercase(),
                email: None,
                name: None,
                avatar_url: None,
                chat_color: None,
                role: TeamRole::Owner,
                disabled: false,
                created_at,
                account_id: None,
                password_salt: Some(salt),
                password_hash: Some(hash),
                extra: Map::new(),
            }],
            invites: Vec::new(),
            sessions: Vec::new(),
            pending_key_rotation: None,
            extra: new_host_extra(),
        };
        self.commit(|store| {
            store.file.hosts.push(host);
            store.state = Some(store.file.hosts.len() - 1);
            Ok(())
        })?;
        self.identity().ok_or_else(|| StoreError::new("The team identity could not be created."))
    }

    /// `setEnabledOnLaunch`.
    pub fn set_enabled_on_launch(&mut self, server_id: &str, enabled: bool) -> Result<()> {
        if self.host()?.server_id != server_id {
            return Err(StoreError::new(MSG_SERVER_NOT_ACTIVE));
        }
        self.commit(|store| {
            let host = store.host_mut()?;
            host.enabled_on_launch = enabled;
            if enabled {
                host.extra.remove(PUBLISH_TURNED_OFF_KEY);
            }
            Ok(())
        })
    }

    /// The owner turned "Publish this server" off by hand: the app does not publish the active host by itself.
    pub fn publish_turned_off(&self) -> bool {
        self.host()
            .ok()
            .is_some_and(|host| host.extra.get(PUBLISH_TURNED_OFF_KEY).and_then(Value::as_bool) == Some(true))
    }

    /// Once for each host: a host that a release before the automatic publish left with "Publish this server" off keeps
    /// it off ([`Self::publish_turned_off`]). A host that this release made, or already checked, does not change.
    pub fn keep_earlier_publish_choice(&mut self) -> Result<()> {
        let Ok(host) = self.host() else { return Ok(()) };
        if host.extra.contains_key(PUBLISH_CHOICE_KEPT_KEY) {
            return Ok(());
        }
        self.commit(|store| {
            let host = store.host_mut()?;
            if !host.enabled_on_launch {
                host.extra.insert(PUBLISH_TURNED_OFF_KEY.to_string(), Value::Bool(true));
            }
            host.extra.insert(PUBLISH_CHOICE_KEPT_KEY.to_string(), Value::Bool(true));
            Ok(())
        })
    }

    /// Saves (or clears) [`Self::publish_turned_off`] for the active host. The flag is kept in the unknown fields of
    /// the host, so older releases keep it when they save the file.
    pub fn set_publish_turned_off(&mut self, server_id: &str, off: bool) -> Result<()> {
        if self.host()?.server_id != server_id {
            return Err(StoreError::new(MSG_SERVER_NOT_ACTIVE));
        }
        if self.publish_turned_off() == off {
            return Ok(());
        }
        self.commit(|store| {
            let host = store.host_mut()?;
            if off {
                host.extra.insert(PUBLISH_TURNED_OFF_KEY.to_string(), Value::Bool(true));
            } else {
                host.extra.remove(PUBLISH_TURNED_OFF_KEY);
            }
            Ok(())
        })
    }

    /// The name of the newest host of this computer that is not the active one (a host of another account).
    pub fn other_account_host_name(&self) -> Option<String> {
        let active = self.state;
        self.file
            .hosts
            .iter()
            .enumerate()
            .rev()
            .find(|(index, _)| Some(*index) != active)
            .map(|(_, host)| host.server_name.clone())
    }

    /// `updateIdentity` without the logo (the logo files are not ported): a new name and/or a new appearance
    /// (`Some(None)` removes it).
    pub fn update_identity(
        &mut self,
        server_name: Option<&str>,
        appearance: Option<Option<Value>>,
    ) -> Result<TeamIdentity> {
        self.host()?;
        if let Some(name) = server_name {
            validate_server_name(name)?;
        }
        if server_name.is_some() || appearance.is_some() {
            self.commit(|store| {
                let host = store.host_mut()?;
                if let Some(name) = server_name {
                    host.server_name = js_trim(name).to_string();
                }
                match appearance {
                    Some(None) => host.server_appearance = None,
                    Some(Some(value)) => host.server_appearance = Some(value),
                    None => {}
                }
                Ok(())
            })?;
        }
        self.identity().ok_or_else(|| StoreError::new(MSG_NOT_CONFIGURED))
    }

    // ------------------------------------------------------------------------------------------------ members

    pub fn list_stored_members(&self) -> Vec<MemberSummary> {
        self.host().map(|host| host.members.iter().map(public_member).collect()).unwrap_or_default()
    }

    /// `listMembers`: stored members plus the members of live remote sessions that are not stored.
    pub fn list_members(&self) -> Result<Vec<MemberSummary>> {
        let mut members: Vec<MemberSummary> = self.host()?.members.iter().map(public_member).collect();
        let now = self.now();
        for remote in self.remote_in_order() {
            if !members.iter().any(|member| member.id == remote.member.id)
                && date_ms(&remote.session_expires_at).is_some_and(|at| at > now)
            {
                members.push(remote.member.clone());
            }
        }
        Ok(members)
    }

    pub fn member(&self, member_id: &str) -> Option<MemberSummary> {
        self.host().ok()?.members.iter().find(|member| member.id == member_id).map(public_member)
    }

    pub fn list_invites(&self) -> Result<Vec<InviteSummary>> {
        Ok(self
            .host()?
            .invites
            .iter()
            .map(|invite| InviteSummary {
                id: invite.id.clone(),
                role: invite.role,
                expires_at: invite.expires_at.clone(),
                used_at: invite.used_at.clone(),
                email: invite.email.clone(),
                permanent: invite.permanent.unwrap_or(false),
                use_count: invite.use_count.unwrap_or(0),
            })
            .collect())
    }

    /// `listSessions`: stored sessions, then live remote sessions. Expired remote sessions are dropped.
    pub fn list_sessions(&mut self) -> Result<Vec<SessionSummary>> {
        let now = self.now();
        self.remote_sessions.retain(|_, session| date_ms(&session.session_expires_at).is_some_and(|at| at > now));
        let host = self.host()?;
        let mut sessions: Vec<SessionSummary> = host
            .sessions
            .iter()
            .map(|session| SessionSummary {
                id: session.id.clone(),
                member_id: session.member_id.clone(),
                username: host
                    .members
                    .iter()
                    .find(|member| member.id == session.member_id)
                    .map_or_else(|| "unknown".to_string(), |member| member.username.clone()),
                created_at: session.created_at.clone(),
                expires_at: session.expires_at.clone(),
            })
            .collect();
        sessions.extend(self.remote_in_order().into_iter().map(|session| SessionSummary {
            id: session.session_id.clone(),
            member_id: session.member.id.clone(),
            username: session.member.username.clone(),
            created_at: session.created_at.clone(),
            expires_at: session.session_expires_at.clone(),
        }));
        Ok(sessions)
    }

    // ------------------------------------------------------------------------------------------- invitations

    /// `createInvite`. `role` is `admin` or `member`.
    pub fn create_invite(&mut self, role: TeamRole, email: Option<&str>, permanent: bool) -> Result<CreatedInvite> {
        if !matches!(role, TeamRole::Admin | TeamRole::Member) {
            return Err(StoreError::new(MSG_INVALID_INVITE_ROLE));
        }
        let email = match email.filter(|text| !js_trim(text).is_empty()) {
            Some(text) => Some(normalize_email(text)?),
            None => None,
        };
        if permanent && email.is_some() {
            return Err(StoreError::new(MSG_PERMANENT_INVITE_EMAIL));
        }
        let now = self.now();
        let host = self.host()?;
        if permanent {
            let count = host.invites.iter().filter(|invite| invite.permanent == Some(true)).count();
            if count >= MAX_PERMANENT_INVITES {
                return Err(StoreError::new(format!(
                    "A host can have up to {MAX_PERMANENT_INVITES} permanent invitation links."
                )));
            }
        } else {
            let active = host
                .invites
                .iter()
                .filter(|invite| {
                    invite.permanent != Some(true)
                        && invite.used_at.is_none()
                        && date_ms(&invite.expires_at).is_some_and(|at| at > now)
                })
                .count();
            if active >= ACTIVE_INVITES {
                return Err(StoreError::new(format!("A host can have up to {ACTIVE_INVITES} active invitations.")));
            }
        }
        let token = random_token()?;
        let invite = StoredInvite {
            id: uuid::Uuid::new_v4().to_string(),
            token_hash: hash_token(&token),
            role,
            expires_at: if permanent {
                PERMANENT_INVITE_EXPIRES_AT.to_string()
            } else {
                iso_from_ms(now + INVITE_TTL_MS)
            },
            used_at: None,
            email: email.clone(),
            permanent: Some(permanent),
            use_count: Some(0),
            extra: Map::new(),
        };
        let created = CreatedInvite {
            id: invite.id.clone(),
            role,
            token,
            expires_at: invite.expires_at.clone(),
            email,
            permanent,
            use_count: 0,
        };
        self.commit(|store| {
            store.host_mut()?.invites.push(invite);
            Ok(())
        })?;
        Ok(created)
    }

    fn usable_invite_index(&self, token: &str) -> Option<usize> {
        let now = self.now();
        let hashed = hash_token(token);
        self.host().ok()?.invites.iter().position(|invite| {
            (invite.permanent == Some(true) || invite.used_at.is_none())
                && date_ms(&invite.expires_at).is_some_and(|at| at > now)
                && safe_text_equal(&invite.token_hash, &hashed)
        })
    }

    /// `previewInvite`.
    pub fn preview_invite(&self, token: &str) -> Result<InvitePreview> {
        let host = self.host()?;
        let index = self.usable_invite_index(token).ok_or_else(|| StoreError::new(MSG_INVITE_INVALID))?;
        let invite = &host.invites[index];
        Ok(InvitePreview {
            role: invite.role,
            expires_at: invite.expires_at.clone(),
            email_bound: invite.email.as_deref().is_some_and(|email| !email.is_empty()),
            permanent: invite.permanent.unwrap_or(false),
        })
    }

    /// `acceptInvite`: join with a user name and a password; the caller gets a signed-in session.
    pub fn accept_invite(&mut self, token: &str, username: &str, password: &str) -> Result<AuthenticatedMember> {
        validate_username(username)?;
        validate_password(password)?;
        self.host()?;
        let name = js_trim(username).to_lowercase();
        let require_join = |store: &Self| -> Result<usize> {
            let host = store.host()?;
            if host.members.iter().any(|member| member.username == name) {
                return Err(StoreError::new(MSG_USERNAME_TAKEN));
            }
            let index = store.usable_invite_index(token).ok_or_else(|| StoreError::new(MSG_INVITE_INVALID))?;
            if host.invites[index].email.as_deref().is_some_and(|email| !email.is_empty()) {
                return Err(StoreError::new(MSG_INVITE_REQUIRES_ACCOUNT));
            }
            require_new_member_seat(host)?;
            Ok(index)
        };
        let invite_index = require_join(self)?;
        let (salt, hash) = hash_password(password)?;
        let role = self.host()?.invites[invite_index].role;
        let member = StoredMember {
            id: uuid::Uuid::new_v4().to_string(),
            username: name,
            email: None,
            name: None,
            avatar_url: None,
            chat_color: None,
            role,
            disabled: false,
            created_at: self.now_iso(),
            account_id: None,
            password_salt: Some(salt),
            password_hash: Some(hash),
            extra: Map::new(),
        };
        let now_iso = self.now_iso();
        self.commit(|store| {
            let host = store.host_mut()?;
            let invite = &mut host.invites[invite_index];
            if invite.permanent == Some(true) {
                invite.use_count = Some(invite.use_count.unwrap_or(0) + 1);
            } else {
                invite.used_at = Some(now_iso);
            }
            host.members.push(member.clone());
            store.create_session(&member)
        })
    }

    /// `login`.
    pub fn login(&mut self, username: &str, password: &str) -> Result<AuthenticatedMember> {
        let wanted = js_trim(username).to_lowercase();
        let member = self
            .host()?
            .members
            .iter()
            .find(|candidate| candidate.username == wanted && !candidate.disabled)
            .filter(|candidate| {
                verify_password(password, candidate.password_salt.as_deref(), candidate.password_hash.as_deref())
            })
            .cloned()
            .ok_or_else(|| StoreError::new(MSG_LOGIN_INCORRECT))?;
        self.commit(|store| store.create_session(&member))
    }

    /// `#createSession`: keeps the newest nine sessions of the member and adds the tenth.
    fn create_session(&mut self, member: &StoredMember) -> Result<AuthenticatedMember> {
        let now = self.now();
        let now_iso = iso_from_ms(now);
        let token = random_token()?;
        let expires_at = iso_from_ms(now + SESSION_TTL_MS);
        let session = StoredSession {
            id: uuid::Uuid::new_v4().to_string(),
            member_id: member.id.clone(),
            token_hash: hash_token(&token),
            expires_at: expires_at.clone(),
            created_at: now_iso,
            extra: Map::new(),
        };
        let host = self.host_mut()?;
        let mut own: Vec<(String, String)> = host
            .sessions
            .iter()
            .filter(|session| session.member_id == member.id)
            .map(|session| (session.created_at.clone(), session.id.clone()))
            .collect();
        own.sort();
        if let Some(excess) = (own.len() + 1).checked_sub(SESSIONS_PER_MEMBER).filter(|excess| *excess > 0) {
            let removed: Vec<&String> = own.iter().take(excess).map(|(_, id)| id).collect();
            host.sessions.retain(|session| !removed.contains(&&session.id));
        }
        host.sessions.push(session);
        Ok(AuthenticatedMember { member: public_member(member), session_token: token, session_expires_at: expires_at })
    }

    /// `authenticate`.
    pub fn authenticate(&self, token: &str) -> Option<MemberSummary> {
        self.authenticate_session(token).map(|info| info.member)
    }

    /// `authenticateSession`: a live remote session, or a stored session of an enabled member.
    pub fn authenticate_session(&self, token: &str) -> Option<SessionInfo> {
        let host = self.state.and_then(|index| self.file.hosts.get(index))?;
        if token.is_empty() {
            return None;
        }
        let hashed = hash_token(token);
        let now = self.now();
        if let Some(remote) = self.remote_sessions.get(&hashed)
            && date_ms(&remote.session_expires_at).is_some_and(|at| at > now)
        {
            return Some(SessionInfo {
                member: remote.member.clone(),
                session_id: remote.session_id.clone(),
                session_expires_at: remote.session_expires_at.clone(),
            });
        }
        let session = host.sessions.iter().find(|candidate| {
            date_ms(&candidate.expires_at).is_some_and(|at| at > now) && safe_text_equal(&candidate.token_hash, &hashed)
        })?;
        let member = host.members.iter().find(|candidate| candidate.id == session.member_id && !candidate.disabled)?;
        Some(SessionInfo {
            member: public_member(member),
            session_id: session.id.clone(),
            session_expires_at: session.expires_at.clone(),
        })
    }

    /// `logout`.
    pub fn logout(&mut self, token: &str) -> Result<()> {
        self.host()?;
        let hashed = hash_token(token);
        self.commit(|store| {
            store.host_mut()?.sessions.retain(|session| !safe_text_equal(&session.token_hash, &hashed));
            Ok(())
        })
    }

    /// `changePassword`: all sessions of the member end.
    pub fn change_password(&mut self, member_id: &str, current_password: &str, next_password: &str) -> Result<()> {
        validate_password(next_password)?;
        let member = self
            .host()?
            .members
            .iter()
            .find(|candidate| candidate.id == member_id)
            .filter(|candidate| {
                verify_password(
                    current_password,
                    candidate.password_salt.as_deref(),
                    candidate.password_hash.as_deref(),
                )
            })
            .ok_or_else(|| StoreError::new(MSG_CURRENT_PASSWORD_INCORRECT))?
            .id
            .clone();
        let (salt, hash) = hash_password(next_password)?;
        self.commit(|store| {
            let host = store.host_mut()?;
            if let Some(stored) = host.members.iter_mut().find(|candidate| candidate.id == member) {
                stored.password_salt = Some(salt);
                stored.password_hash = Some(hash);
            }
            host.sessions.retain(|session| session.member_id != member);
            Ok(())
        })
    }

    /// `updateMember`: a role (`admin` or `member`) and/or the disabled flag. A disabled member loses the sessions.
    pub fn update_member(
        &mut self,
        member_id: &str,
        role: Option<TeamRole>,
        disabled: Option<bool>,
    ) -> Result<MemberSummary> {
        let host = self.host()?;
        let member = host
            .members
            .iter()
            .find(|candidate| candidate.id == member_id)
            .ok_or_else(|| StoreError::new(MSG_MEMBER_NOT_FOUND))?;
        let role_before = member.role;
        if role_before == TeamRole::Owner {
            return Err(StoreError::new(MSG_OWNER_CANNOT_CHANGE));
        }
        if disabled == Some(false) && member.disabled {
            require_member_seat(host)?;
        }
        if let Some(role) = role
            && !matches!(role, TeamRole::Admin | TeamRole::Member)
        {
            return Err(StoreError::new(MSG_INVALID_ROLE));
        }
        let id = member.id.clone();
        let updated = self.commit(|store| {
            let host = store.host_mut()?;
            let Some(member) = host.members.iter_mut().find(|candidate| candidate.id == id) else {
                return Err(StoreError::new(MSG_MEMBER_NOT_FOUND));
            };
            if let Some(role) = role {
                member.role = role;
            }
            if let Some(disabled) = disabled {
                member.disabled = disabled;
            }
            let now_disabled = member.disabled;
            let summary = public_member(member);
            if now_disabled {
                host.sessions.retain(|session| session.member_id != id);
            }
            Ok(summary)
        })?;
        if updated.disabled || updated.role != role_before {
            self.close_remote_sessions_of(&updated.id);
        }
        Ok(updated)
    }

    /// `removeMember`.
    pub fn remove_member(&mut self, member_id: &str) -> Result<()> {
        let member = self
            .host()?
            .members
            .iter()
            .find(|candidate| candidate.id == member_id)
            .ok_or_else(|| StoreError::new(MSG_MEMBER_NOT_FOUND))?;
        if member.role == TeamRole::Owner {
            return Err(StoreError::new(MSG_OWNER_CANNOT_REMOVE));
        }
        self.commit(|store| {
            let host = store.host_mut()?;
            host.members.retain(|candidate| candidate.id != member_id);
            host.sessions.retain(|session| session.member_id != member_id);
            Ok(())
        })?;
        self.close_remote_sessions_of(member_id);
        Ok(())
    }

    /// `revokeSession`: also closes a remote session with that id.
    pub fn revoke_session(&mut self, session_id: &str) -> Result<()> {
        self.host()?;
        self.commit(|store| {
            store.host_mut()?.sessions.retain(|session| session.id != session_id);
            store.close_remote_session(session_id);
            Ok(())
        })
    }

    /// `revokeInvite`.
    pub fn revoke_invite(&mut self, invite_id: &str) -> Result<()> {
        self.host()?;
        self.commit(|store| {
            store.host_mut()?.invites.retain(|invite| invite.id != invite_id);
            Ok(())
        })
    }

    // ----------------------------------------------------------------------------------------- remote sessions

    /// `openRemoteSession`: a WebRTC peer that the control plane vouched for gets a session that lives in memory.
    pub fn open_remote_session(&mut self, input: RemoteSessionInput) -> Result<AuthenticatedMember> {
        let token = random_token()?;
        let now = self.now();
        let expires_at = iso_from_ms(input.expires_at.unwrap_or(now + SESSION_TTL_MS));
        let stored = self.host()?.members.iter().find(|member| member.id == input.membership_id).map(public_member);
        let member = match stored {
            Some(mut member) => {
                member.role = input.role;
                member.disabled = false;
                member
            }
            None => MemberSummary {
                id: input.membership_id.clone(),
                username: input.user_id.clone(),
                email: None,
                name: None,
                avatar_url: None,
                chat_color: None,
                role: input.role,
                created_at: iso_from_ms(now),
                disabled: false,
            },
        };
        self.insert_remote_session(
            hash_token(&token),
            RemoteSession {
                member: member.clone(),
                session_id: input.session_id,
                created_at: iso_from_ms(now),
                session_expires_at: expires_at.clone(),
                sequence: 0,
            },
        );
        Ok(AuthenticatedMember { member, session_token: token, session_expires_at: expires_at })
    }

    /// A remote session the TS store holds, copied in for a stateless request (`team:host.handle`): the member and
    /// session lists and the session revoke see it as TS does. Its key is not a token hash, so no bearer token ever
    /// authenticates through a copy.
    pub fn seed_remote_session(&mut self, seed: RemoteSessionSeed) {
        let key = format!("seed:{}", self.remote_sequence);
        self.insert_remote_session(
            key,
            RemoteSession {
                member: seed.member,
                session_id: seed.session_id,
                created_at: seed.created_at,
                session_expires_at: seed.session_expires_at,
                sequence: 0,
            },
        );
    }

    fn insert_remote_session(&mut self, key: String, mut session: RemoteSession) {
        self.remote_sequence += 1;
        session.sequence = self.remote_sequence;
        self.remote_sessions.insert(key, session);
    }

    /// The remote sessions in the order they were opened (the order of the TS `Map`).
    fn remote_in_order(&self) -> Vec<&RemoteSession> {
        let mut remote: Vec<&RemoteSession> = self.remote_sessions.values().collect();
        remote.sort_by_key(|session| session.sequence);
        remote
    }

    /// `closeRemoteSession`.
    pub fn close_remote_session(&mut self, session_id: &str) {
        self.remote_sessions.retain(|_, session| session.session_id != session_id);
    }

    fn close_remote_sessions_of(&mut self, member_id: &str) {
        self.remote_sessions.retain(|_, session| session.member.id != member_id);
    }

    pub fn remote_sessions_of(&self, member_id: &str) -> Vec<String> {
        let own = self.remote_in_order().into_iter().filter(|session| session.member.id == member_id);
        own.map(|session| session.session_id.clone()).collect()
    }

    pub fn session_life(&self, session_id: &str) -> Option<SessionLife> {
        let life = |expires_at: &str, stored| SessionLife { expires_at: date_ms(expires_at).unwrap_or(0), stored };
        if let Some(remote) = self.remote_in_order().into_iter().rev().find(|session| session.session_id == session_id) {
            return Some(life(&remote.session_expires_at, false));
        }
        let session = self.host().ok()?.sessions.iter().find(|session| session.id == session_id)?;
        Some(life(&session.expires_at, true))
    }

    /// `isStoredOwnerSession`: a stored session of the owner.
    pub fn is_stored_owner_session(&self, session_id: &str) -> bool {
        let Some(owner) = self.owner_member_id() else { return false };
        self.host().is_ok_and(|host| {
            host.sessions.iter().any(|session| session.id == session_id && session.member_id == owner)
        })
    }
}

/// `{ fingerprint, record: structuredClone(record) }` of `legacyImport`.
fn json_import(fingerprint: &str, record: &Value) -> Value {
    let mut import = Map::new();
    import.insert("fingerprint".into(), Value::String(fingerprint.to_string()));
    import.insert("record".into(), record.clone());
    Value::Object(import)
}

/// `isEmptyStoredFile`: `contents.replaceAll("\0", "").trim() === ""` with JS trim (a lone U+FEFF is empty, U+0085
/// is not).
fn is_empty_stored_file(text: &str) -> bool {
    js_trim(&text.replace('\0', "")).is_empty()
}

pub fn system_clock() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn public_member(member: &StoredMember) -> MemberSummary {
    let chat_color = member
        .chat_color
        .as_ref()
        .filter(|value| crate::ipc::is_avatar_color(Some(value)))
        .and_then(|value| value.as_str().map(str::to_string));
    MemberSummary {
        id: member.id.clone(),
        username: member.username.clone(),
        email: member.email.clone(),
        name: member.name.clone(),
        avatar_url: member.avatar_url.clone(),
        chat_color,
        role: member.role,
        created_at: member.created_at.clone(),
        disabled: member.disabled,
    }
}

/// `serverAppearanceOrNull`.
fn appearance_or_null(value: Option<&Value>) -> Option<Value> {
    const SHAPES: [&str; 10] =
        ["squircle", "cercle", "galet", "capsule", "carre", "losange", "triangle", "pentagone", "hexagone", "nuage"];
    let map = value?.as_object()?;
    let shape = map.get("shape")?.as_str().filter(|shape| SHAPES.contains(shape))?;
    let color = map.get("color");
    let color_ok = match color {
        Some(Value::Null) => true,
        Some(Value::String(text)) => {
            text.len() == 7
                && text.starts_with('#')
                && text[1..].bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        }
        _ => false,
    };
    color_ok.then(|| serde_json::json!({ "shape": shape, "color": color }))
}

fn identity_of(host: &StoredTeam) -> TeamIdentity {
    TeamIdentity {
        server_id: host.server_id.clone(),
        server_name: host.server_name.clone(),
        fingerprint: fingerprint(&host.public_key),
        public_key: host.public_key.clone(),
        enabled_on_launch: host.enabled_on_launch,
        logo_version: host
            .server_logo
            .as_ref()
            .and_then(|logo| logo.get("version"))
            .and_then(Value::as_str)
            .map(str::to_string),
        appearance: appearance_or_null(host.server_appearance.as_ref()),
    }
}

fn require_new_member_seat(host: &StoredTeam) -> Result<()> {
    if host.members.len() >= TEAM_MEMBERS {
        return Err(StoreError::new(format!("A host can have up to {TEAM_MEMBERS} members.")));
    }
    require_member_seat(host)
}

fn require_member_seat(host: &StoredTeam) -> Result<()> {
    if host.members.iter().filter(|member| !member.disabled).count() >= DEFAULT_TEAM_MEMBER_LIMIT {
        return Err(StoreError::new(format!("A host can have up to {DEFAULT_TEAM_MEMBER_LIMIT} members.")));
    }
    Ok(())
}

/// The store behind a lock, as the auth layer and the route handlers hold it.
#[derive(Clone)]
pub struct SharedTeamStore(Arc<StoreLock>);

struct StoreLock {
    store: Mutex<TeamStore>,
    /// The mark of the thread that holds the lock, or 0.
    holder: AtomicUsize,
    /// The member id of the owner after the last change, for a reader that must not wait for the store.
    owner: RwLock<Option<String>>,
}

/// The store while its lock is held.
pub struct LockedTeamStore<'a> {
    store: MutexGuard<'a, TeamStore>,
    lock: &'a StoreLock,
    changed: bool,
}

impl Deref for LockedTeamStore<'_> {
    type Target = TeamStore;

    fn deref(&self) -> &TeamStore {
        &self.store
    }
}

impl DerefMut for LockedTeamStore<'_> {
    fn deref_mut(&mut self) -> &mut TeamStore {
        self.changed = true;
        &mut self.store
    }
}

impl Drop for LockedTeamStore<'_> {
    fn drop(&mut self) {
        if self.changed {
            *self.lock.owner.write().unwrap_or_else(PoisonError::into_inner) = self.store.owner_member_id();
        }
        self.lock.holder.store(0, Ordering::Relaxed);
    }
}

fn thread_mark() -> usize {
    thread_local!(static MARK: u8 = const { 0 });
    MARK.with(|mark| std::ptr::from_ref(mark).addr())
}

impl SharedTeamStore {
    pub fn new(store: TeamStore) -> Self {
        let owner = RwLock::new(store.owner_member_id());
        Self(Arc::new(StoreLock { store: Mutex::new(store), holder: AtomicUsize::new(0), owner }))
    }

    /// `teamStore.configured ? teamStore.getOwnerMemberId() : null`. It does not wait for the lock, so also a thread that
    /// has the lock may ask.
    pub fn owner_member_id(&self) -> Option<String> {
        self.0.owner.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Panics when this thread has the lock already. It would wait for itself, and each request to this host would wait
    /// for it: so one request fails, and the host goes on.
    pub fn lock(&self) -> LockedTeamStore<'_> {
        let own = thread_mark();
        assert_ne!(self.0.holder.load(Ordering::Relaxed), own, "this thread has the lock of the team store already");
        let store = self.0.store.lock().unwrap_or_else(PoisonError::into_inner);
        self.0.holder.store(own, Ordering::Relaxed);
        LockedTeamStore { store, lock: &self.0, changed: false }
    }
}

impl SessionStore for SharedTeamStore {
    fn authenticate_session(&self, token: &str) -> Option<AuthenticatedSession> {
        let info = self.lock().authenticate_session(token)?;
        Some(AuthenticatedSession {
            member: info.member.auth_member(),
            session_id: info.session_id,
            session_expires_at: info.session_expires_at,
        })
    }
}
