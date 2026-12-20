//! The account layer of `src/main/team-store.ts` (owner: SRV2, used by `codebot-host`): the active host of the
//! signed-in account (`activateAccount`, `deactivate`, `unbindActiveHost`), a host created for an account
//! (`configureWithAccount`, with its logo file), the owner check (`assertOwnerAccount`), the identity change with the
//! logo (`updateIdentity`), the host key change (`beginKeyRotation`, `completeKeyRotation`, `discardKeyRotation`,
//! `getPendingKeyHandover`), the account directory (`syncAccount`, `syncRemoteDirectory`, `memberAccounts`), the owner
//! change (`transferOwnership`) and the logo file (`resolveLogo`).
//!
//! The same texts and order of checks as TypeScript. As in the rest of this store, a failed write puts the memory back.
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use super::{
    AuthenticatedMember, MSG_INVITE_INVALID, require_new_member_seat,
};
use super::{
    MSG_ALREADY_CONFIGURED, MSG_NOT_CONFIGURED, MSG_SERVER_NOT_ACTIVE, MemberSummary, Result, StoreError, StoredMember,
    StoredTeam, TeamIdentity, TeamRole, TeamStore, fingerprint, generate_key_pair, iso_from_ms,
    normalize_email, owner_account_id, owner_of, public_member, sign_message, utf16_len, validate_server_name,
};
use crate::js::js_trim;

/// `error.team.inviteEmailMismatch`.
pub const MSG_INVITE_EMAIL_MISMATCH: &str = "This invitation belongs to a different email address.";
/// `error.team.memberDisabled`.
pub const MSG_MEMBER_DISABLED: &str = "This team member is disabled.";
/// `error.team.accountNotMember`.
pub const MSG_ACCOUNT_NOT_MEMBER: &str = "This CodeBot account is not a member of the team.";
pub const MSG_OWNER_NOT_LINKED: &str = "This host is not linked to an CodeBot owner account.";
pub const MSG_OWNER_EMAIL_REQUIRED: &str = "Sign in with the CodeBot email that created this host.";
pub const MSG_ACCOUNT_CHANGED_DURING_CREATE: &str = "The signed-in account changed while this server was being created.";
pub const MSG_ACCOUNT_NAME_TOO_LONG: &str = "Account name is too long.";
pub const MSG_AVATAR_URL_TOO_LONG: &str = "The account avatar URL is too long.";
pub const MSG_AVATAR_URL_INVALID: &str = "The account avatar URL is invalid.";
pub const MSG_OWNER_MEMBERSHIP_CONFLICT: &str = "The control-plane owner membership conflicts with this host.";
pub const MSG_OWNER_IDENTITY_MISMATCH: &str = "The control-plane owner identity does not match this host.";
pub const MSG_KEY_ROTATION_MISSING: &str = "No server key change is waiting.";
pub const MSG_LOGO_INVALID: &str = "Choose a valid PNG, JPEG, or WebP image up to 512 KB.";
pub const MSG_THIS_NOT_CONFIGURED: &str = "This CodeBot has not been configured.";
/// `INPUT_LIMITS.accountName`, `INPUT_LIMITS.avatarUrl`, `AVATAR_IMAGE_LIMITS.storedBytes`.
const ACCOUNT_NAME_LIMIT: usize = 120;
const AVATAR_URL_LIMIT: usize = 2_048;
const AVATAR_STORED_BYTES: usize = 512 * 1024;

/// `CentralAuthUser`: the signed-in CodeBot account. `chat_color` is `None` when the field is absent
/// (`undefined`), `Some(None)` for `null`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CentralUser {
    pub id: String,
    pub email: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub chat_color: Option<Option<String>>,
}

/// `RemoteDirectoryMember`: a member of the account directory of the control plane.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteDirectoryMember {
    pub membership_id: String,
    pub email: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub chat_color: Option<Option<String>>,
    pub role: TeamRole,
    /// `active` or `revoked`.
    pub active: bool,
    /// Epoch milliseconds.
    pub created_at: f64,
    pub rejoined_at: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DirectorySync {
    pub closed: Vec<String>,
    pub without_access: Vec<String>,
    pub newly_removed: Vec<String>,
}

const REJOINED_AT: &str = "rejoinedAt";

/// `AvatarImageInput`: `{ mimeType, bytes }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvatarImage {
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// `isValidAvatarImage(mimeType, bytes)` (`packages/contracts/src/avatar-images.ts`).
pub fn is_valid_avatar_image(mime_type: &str, bytes: &[u8]) -> bool {
    if avatar_file_extension(mime_type).is_none() || bytes.is_empty() || bytes.len() > AVATAR_STORED_BYTES {
        return false;
    }
    let has = |expected: &[u8], offset: usize| bytes.get(offset..offset + expected.len()) == Some(expected);
    match mime_type {
        "image/png" => has(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a], 0),
        "image/jpeg" => has(&[0xff, 0xd8, 0xff], 0),
        _ => has(&[0x52, 0x49, 0x46, 0x46], 0) && has(&[0x57, 0x45, 0x42, 0x50], 8),
    }
}

/// `avatarFileExtension(mimeType)`; `None` for a type that is not an avatar type.
pub fn avatar_file_extension(mime_type: &str) -> Option<&'static str> {
    match mime_type {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

/// The logo file of the active host (`resolveLogo`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogoFile {
    pub path: PathBuf,
    pub mime_type: String,
    pub version: String,
}

/// `memberAccounts()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberAccount {
    pub member_id: String,
    pub account_id: String,
    pub owner: bool,
}

/// `normalizeName(value)`: trimmed, at most 120 UTF-16 units, `None` when empty.
pub fn normalize_name(value: Option<&str>) -> Result<Option<String>> {
    let normalized = js_trim(value.unwrap_or_default());
    if utf16_len(normalized) > ACCOUNT_NAME_LIMIT {
        return Err(StoreError::new(MSG_ACCOUNT_NAME_TOO_LONG));
    }
    Ok((!normalized.is_empty()).then(|| normalized.to_string()))
}

/// `normalizeAvatarUrl(value)`: `new URL(value).toString()` of an `http:` or `https:` URL; `new URL` throws a
/// `TypeError` ("Invalid URL") for text that is not a URL.
pub fn normalize_avatar_url(value: Option<&str>) -> Result<Option<String>> {
    let Some(value) = value.filter(|value| !value.is_empty()) else { return Ok(None) };
    if utf16_len(value) > AVATAR_URL_LIMIT {
        return Err(StoreError::new(MSG_AVATAR_URL_TOO_LONG));
    }
    let url = url::Url::parse(value).map_err(|_| StoreError::type_error("Invalid URL"))?;
    if url.scheme() != "https" && url.scheme() != "http" {
        return Err(StoreError::new(MSG_AVATAR_URL_INVALID));
    }
    Ok(Some(url.to_string()))
}

/// `isAvatarColor(value)`: `#rrggbb` in lowercase.
pub fn is_avatar_color(value: &str) -> bool {
    value.len() == 7
        && value.starts_with('#')
        && value[1..].bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_color(value: &Option<Option<String>>) -> Option<&str> {
    value.as_ref().and_then(|color| color.as_deref()).filter(|color| is_avatar_color(color))
}

/// `applyChatColor(member, chatColor)`: absent keeps it, a valid color sets it, anything else removes it.
fn apply_chat_color(member: &mut StoredMember, chat_color: &Option<Option<String>>) {
    if chat_color.is_none() {
        return;
    }
    member.chat_color = valid_color(chat_color).map(|color| Value::String(color.to_string()));
}

fn stored_color(member: &StoredMember) -> Option<String> {
    member.chat_color.as_ref().and_then(Value::as_str).map(str::to_string)
}

/// The owner of a host that predates accounts: no account and no email.
fn is_unbound(host: &StoredTeam) -> bool {
    owner_of(host).is_some_and(|owner| owner.account_id.is_none() && owner.email.is_none())
}

impl TeamStore {
    /// Where the logo files live: `<file>.assets/logo` next to the store file (`#logoRoot`).
    pub fn logo_root(&self) -> Option<&Path> {
        self.assets.logo_root.as_deref()
    }

    /// `activateAccount(user)`: the host of the account becomes the active one (its owner account, else a host of the
    /// same owner email without an account, else a host that predates accounts, which is then bound to the account).
    /// The file is saved when it has hosts; a failed save puts the file back and leaves no active host.
    pub fn activate_account(&mut self, user: &CentralUser) -> Result<()> {
        let email = normalize_email(&user.email)?;
        let rollback = self.file.clone();
        let unbound = self.file.hosts.iter().position(is_unbound);
        let mut by_email = None;
        for (index, host) in self.file.hosts.iter().enumerate() {
            let Some(owner) = owner_of(host) else { continue };
            if owner.account_id.is_some() {
                continue;
            }
            if let Some(owner_email) = owner.email.as_deref()
                && normalize_email(owner_email)? == email
            {
                by_email = Some(index);
                break;
            }
        }
        let state = self
            .file
            .hosts
            .iter()
            .position(|host| owner_account_id(host) == Some(user.id.as_str()))
            .or(by_email)
            .or(unbound);
        self.state = state;
        self.file.active_account_id = Some(user.id.clone());
        if let Some(index) = state {
            if Some(index) == unbound
                && let Some(owner) = self.file.hosts[index].members.iter_mut().find(|member| member.role == TeamRole::Owner)
            {
                owner.account_id = Some(user.id.clone());
                owner.email = Some(email.clone());
            }
            self.apply_account(user)?;
            self.drop_expired();
        }
        if self.file.hosts.is_empty() {
            return Ok(());
        }
        self.persist_file().inspect_err(|_| {
            self.file = rollback;
            self.state = None;
        })
    }

    /// `unbindActiveHost()`: no active host until the next activation (nothing is saved).
    pub fn unbind_active_host(&mut self) {
        self.state = None;
    }

    /// `deactivate()`: no active host and no active account (saved when the file has hosts).
    pub fn deactivate(&mut self) -> Result<()> {
        let previous = (self.state, self.file.active_account_id.clone());
        self.state = None;
        self.file.active_account_id = None;
        if self.file.hosts.is_empty() {
            return Ok(());
        }
        self.persist_file().inspect_err(|_| (self.state, self.file.active_account_id) = previous)
    }

    /// `assertOwnerAccount(user)`: the signed-in account owns the active host.
    pub fn assert_owner_account(&self, user: &CentralUser) -> Result<()> {
        let owner = self.state.and_then(|index| self.file.hosts.get(index)).and_then(owner_of);
        let Some(owner) = owner.filter(|owner| owner.email.as_deref().is_some_and(|email| !email.is_empty())) else {
            return Err(StoreError::new(MSG_OWNER_NOT_LINKED));
        };
        let matches = match owner.account_id.as_deref().filter(|id| !id.is_empty()) {
            Some(account_id) => account_id == user.id,
            None => normalize_email(&user.email)? == normalize_email(owner.email.as_deref().unwrap_or_default())?,
        };
        if matches { Ok(()) } else { Err(StoreError::new(MSG_OWNER_EMAIL_REQUIRED)) }
    }

    /// `#hostFor(accountId, email)` and the ownerless host check of `#assertNoHostFor`.
    fn assert_no_host_for(&self, account_id: &str, email: &str) -> Result<()> {
        let ownerless = self.file.hosts.iter().any(|host| {
            owner_of(host).is_some_and(|owner| {
                owner.account_id.as_deref().unwrap_or_default().is_empty()
                    && owner.email.as_deref().unwrap_or_default().is_empty()
            })
        });
        let mut found = false;
        for host in &self.file.hosts {
            let Some(owner) = owner_of(host) else { continue };
            let matches = match owner.account_id.as_deref().filter(|id| !id.is_empty()) {
                Some(id) => id == account_id,
                None => match owner.email.as_deref().filter(|email| !email.is_empty()) {
                    Some(owner_email) => normalize_email(owner_email)? == email,
                    None => false,
                },
            };
            if matches {
                found = true;
                break;
            }
        }
        if found || ownerless { Err(StoreError::new(MSG_ALREADY_CONFIGURED)) } else { Ok(()) }
    }

    /// `configureWithAccount(serverName, user, logo)`: a new host owned by the account, made the active one.
    pub fn configure_with_account(
        &mut self,
        server_name: &str,
        user: &CentralUser,
        logo: Option<&AvatarImage>,
    ) -> Result<TeamIdentity> {
        let email = normalize_email(&user.email)?;
        self.assert_no_host_for(&user.id, &email)?;
        validate_server_name(server_name)?;
        let (public_key, private_key) = generate_key_pair()?;
        let server_logo = match logo {
            Some(image) => Some(self.write_logo(image)?),
            None => None,
        };
        let created = (|| -> Result<StoredTeam> {
            let mut owner = StoredMember {
                id: uuid::Uuid::new_v4().to_string(),
                username: email.clone(),
                email: Some(email.clone()),
                name: normalize_name(user.name.as_deref())?,
                avatar_url: normalize_avatar_url(user.avatar_url.as_deref())?,
                chat_color: None,
                role: TeamRole::Owner,
                disabled: false,
                created_at: self.now_iso(),
                account_id: Some(user.id.clone()),
                password_salt: None,
                password_hash: None,
                extra: Map::new(),
            };
            owner.chat_color = valid_color(&user.chat_color).map(|color| Value::String(color.to_string()));
            Ok(StoredTeam {
                version: 1,
                server_id: uuid::Uuid::new_v4().to_string(),
                server_name: js_trim(server_name).to_string(),
                enabled_on_launch: false,
                public_key,
                private_key,
                server_logo: server_logo.clone(),
                server_appearance: None,
                members: vec![owner],
                invites: Vec::new(),
                sessions: Vec::new(),
                pending_key_rotation: None,
                extra: super::new_host_extra(),
            })
        })();
        let saved = created.and_then(|created| {
            self.commit(|store| {
                store.file.hosts.push(created);
                store.state = Some(store.file.hosts.len() - 1);
                store.file.active_account_id = Some(user.id.clone());
                Ok(())
            })
        });
        if let Err(error) = saved {
            if let Some(logo) = &server_logo {
                self.remove_logo(logo);
            }
            return Err(error);
        }
        self.identity().ok_or_else(|| StoreError::new(MSG_ACCOUNT_CHANGED_DURING_CREATE))
    }

    /// `updateIdentity(input)` with the logo: `server_name`, `logo` (`Some(None)` removes it) and `appearance`
    /// (`Some(None)` removes it; a value is the checked appearance).
    pub fn update_identity_with_logo(
        &mut self,
        server_name: Option<&str>,
        logo: Option<Option<&AvatarImage>>,
        appearance: Option<Option<Value>>,
    ) -> Result<TeamIdentity> {
        self.host()?;
        if let Some(name) = server_name {
            validate_server_name(name)?;
        }
        if server_name.is_none() && logo.is_none() && appearance.is_none() {
            return self.identity().ok_or_else(|| StoreError::new(MSG_THIS_NOT_CONFIGURED));
        }
        let previous_logo = self.host()?.server_logo.clone();
        let next_logo = match logo {
            None => previous_logo.clone(),
            Some(None) => None,
            Some(Some(image)) => Some(self.write_logo(image)?),
        };
        let version = |logo: &Option<Value>| logo.as_ref().and_then(|l| l.get("version")).cloned();
        let saved = self.commit(|store| {
            let host = store.host_mut()?;
            if let Some(name) = server_name {
                host.server_name = js_trim(name).to_string();
            }
            host.server_logo = next_logo.clone();
            match &appearance {
                Some(None) => host.server_appearance = None,
                Some(Some(value)) => host.server_appearance = Some(value.clone()),
                None => {}
            }
            Ok(())
        });
        if let Err(error) = saved {
            if let Some(logo) = &next_logo
                && version(&next_logo) != version(&previous_logo)
            {
                self.remove_logo(logo);
            }
            return Err(error);
        }
        if let Some(logo) = &previous_logo
            && version(&previous_logo) != version(&next_logo)
        {
            self.remove_logo(logo);
        }
        self.identity().ok_or_else(|| StoreError::new(MSG_SERVER_NOT_ACTIVE))
    }

    /// `getPendingKeyHandover()`.
    pub fn pending_key_handover(&self) -> Option<Value> {
        self.host().ok()?.pending_key_rotation.as_ref()?.get("handover").cloned()
    }

    /// `beginKeyRotation()`: a new key pair and the handover statement signed with the old and the new key, kept until
    /// the control plane answers. A waiting handover is returned again.
    pub fn begin_key_rotation(&mut self) -> Result<Value> {
        let host = self.host()?;
        if let Some(handover) = host.pending_key_rotation.as_ref().and_then(|pending| pending.get("handover")) {
            return Ok(handover.clone());
        }
        let (public_key, private_key) = generate_key_pair()?;
        let issued_at = self.now();
        let statement = host_key_handover_statement(&host.server_id, issued_at, &host.public_key, &public_key);
        let handover = json!({
            "hostId": host.server_id,
            "issuedAt": issued_at,
            "previousPublicKey": host.public_key,
            "publicKey": public_key,
            "previousSignature": sign_message(&host.private_key, &statement)?,
            "signature": sign_message(&private_key, &statement)?,
        });
        let pending = json!({ "publicKey": public_key, "privateKey": private_key, "handover": handover });
        self.commit(|store| {
            store.host_mut()?.pending_key_rotation = Some(pending);
            Ok(())
        })?;
        Ok(handover)
    }

    /// `completeKeyRotation(handover)`: the waiting key becomes the host key.
    pub fn complete_key_rotation(&mut self, handover_public_key: &str) -> Result<TeamIdentity> {
        let host = self.host()?;
        let pending = host.pending_key_rotation.clone();
        let matches = pending
            .as_ref()
            .and_then(|pending| pending.pointer("/handover/publicKey"))
            .and_then(Value::as_str)
            .is_some_and(|key| key == handover_public_key);
        let Some(pending) = pending.filter(|_| matches) else {
            return Err(StoreError::new(MSG_KEY_ROTATION_MISSING));
        };
        let text = |key: &str| pending.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
        let (public_key, private_key) = (text("publicKey"), text("privateKey"));
        self.commit(|store| {
            let host = store.host_mut()?;
            host.public_key = public_key;
            host.private_key = private_key;
            host.pending_key_rotation = None;
            Ok(())
        })?;
        self.identity().ok_or_else(|| StoreError::new(MSG_NOT_CONFIGURED))
    }

    /// `discardKeyRotation(handover)`: the waiting key is dropped (nothing when another one waits).
    pub fn discard_key_rotation(&mut self, handover_public_key: &str) -> Result<()> {
        let host = self.host()?;
        let matches = host
            .pending_key_rotation
            .as_ref()
            .and_then(|pending| pending.pointer("/handover/publicKey"))
            .and_then(Value::as_str)
            .is_some_and(|key| key == handover_public_key);
        if !matches {
            return Ok(());
        }
        self.commit(|store| {
            store.host_mut()?.pending_key_rotation = None;
            Ok(())
        })
    }

    /// `syncAccount(user)`: the member of the account takes its email, name, picture and color. True when it changed
    /// (then the file is saved).
    pub fn sync_account(&mut self, user: &CentralUser) -> Result<bool> {
        self.host()?;
        let before = (self.file.clone(), self.state);
        if !self.apply_account(user)? {
            return Ok(false);
        }
        if let Err(error) = self.persist_file() {
            (self.file, self.state) = before;
            return Err(error);
        }
        Ok(true)
    }

    /// `#applyAccount(user)`: the member of the account (by account, else by email) takes its fields.
    fn apply_account(&mut self, user: &CentralUser) -> Result<bool> {
        let email = normalize_email(&user.email)?;
        let host = self.host_mut()?;
        let index = host
            .members
            .iter()
            .position(|member| member.account_id.as_deref() == Some(user.id.as_str()))
            .or_else(|| {
                host.members.iter().position(|member| {
                    member.email.as_deref() == Some(email.as_str()) || member.username == email
                })
            });
        let Some(index) = index else { return Ok(false) };
        let name = normalize_name(user.name.as_deref())?;
        let avatar_url = normalize_avatar_url(user.avatar_url.as_deref())?;
        let member = &mut host.members[index];
        let chat_color = match &user.chat_color {
            None => stored_color(member),
            Some(color) => color.clone(),
        };
        if member.email.as_deref() == Some(email.as_str())
            && member.account_id.as_deref() == Some(user.id.as_str())
            && member.username == email
            && member.name == name
            && member.avatar_url == avatar_url
            && stored_color(member) == chat_color
        {
            return Ok(false);
        }
        member.email = Some(email.clone());
        member.account_id = Some(user.id.clone());
        member.username = email;
        member.name = name;
        member.avatar_url = avatar_url;
        apply_chat_color(member, &user.chat_color);
        Ok(true)
    }

    /// `acceptInviteWithAccount(token, user)`: the account joins with the invitation. A member of the same email (or
    /// user name) takes the account; else a new member gets the role of the invitation. Then a session.
    pub fn accept_invite_with_account(&mut self, token: &str, user: &CentralUser) -> Result<AuthenticatedMember> {
        self.host()?;
        let email = normalize_email(&user.email)?;
        let invite_index = self.usable_invite_index(token).ok_or_else(|| StoreError::new(MSG_INVITE_INVALID))?;
        let host = self.host()?;
        let invite = &host.invites[invite_index];
        if invite.email.as_deref().is_some_and(|wanted| !wanted.is_empty() && wanted != email) {
            return Err(StoreError::new(MSG_INVITE_EMAIL_MISMATCH));
        }
        let role = invite.role;
        let existing =
            host.members.iter().position(|member| member.email.as_deref() == Some(email.as_str()) || member.username == email);
        let now_iso = self.now_iso();
        if let Some(index) = existing {
            if host.members[index].disabled {
                return Err(StoreError::new(MSG_MEMBER_DISABLED));
            }
            let name = normalize_name(user.name.as_deref())?;
            let avatar_url = normalize_avatar_url(user.avatar_url.as_deref())?;
            return self.commit(|store| {
                let host = store.host_mut()?;
                let member = &mut host.members[index];
                member.email = Some(email.clone());
                member.account_id = Some(user.id.clone());
                member.username = email;
                member.name = name;
                member.avatar_url = avatar_url;
                apply_chat_color(member, &user.chat_color);
                let member = member.clone();
                consume_invite(host, invite_index, now_iso);
                store.create_session(&member)
            });
        }
        require_new_member_seat(host)?;
        let name = normalize_name(user.name.as_deref())?;
        let avatar_url = normalize_avatar_url(user.avatar_url.as_deref())?;
        let mut member = StoredMember {
            id: uuid::Uuid::new_v4().to_string(),
            username: email.clone(),
            email: Some(email),
            name,
            avatar_url,
            chat_color: None,
            role,
            disabled: false,
            created_at: now_iso.clone(),
            account_id: Some(user.id.clone()),
            password_salt: None,
            password_hash: None,
            extra: Map::new(),
        };
        // `...(isAvatarColor(user.chatColor) ? { chatColor } : {})`.
        if let Some(Some(color)) = &user.chat_color
            && is_avatar_color(color)
        {
            member.chat_color = Some(Value::String(color.clone()));
        }
        self.commit(|store| {
            let host = store.host_mut()?;
            consume_invite(host, invite_index, now_iso);
            host.members.push(member.clone());
            store.create_session(&member)
        })
    }

    /// `loginWithAccount(user)`: the enabled member of the account's email (or user name) takes the account, then a
    /// session.
    pub fn login_with_account(&mut self, user: &CentralUser) -> Result<AuthenticatedMember> {
        self.host()?;
        let email = normalize_email(&user.email)?;
        let index = self
            .host()?
            .members
            .iter()
            .position(|member| {
                (member.email.as_deref() == Some(email.as_str()) || member.username == email) && !member.disabled
            })
            .ok_or_else(|| StoreError::new(MSG_ACCOUNT_NOT_MEMBER))?;
        let name = normalize_name(user.name.as_deref())?;
        let avatar_url = normalize_avatar_url(user.avatar_url.as_deref())?;
        self.commit(|store| {
            let host = store.host_mut()?;
            let member = &mut host.members[index];
            member.email = Some(email.clone());
            member.account_id = Some(user.id.clone());
            member.username = email;
            member.name = name;
            member.avatar_url = avatar_url;
            apply_chat_color(member, &user.chat_color);
            let member = member.clone();
            store.create_session(&member)
        })
    }

    /// `memberAccounts()`.
    pub fn member_accounts(&self) -> Result<Vec<MemberAccount>> {
        Ok(self
            .host()?
            .members
            .iter()
            .filter_map(|member| {
                Some(MemberAccount {
                    member_id: member.id.clone(),
                    account_id: member.account_id.clone()?,
                    owner: member.role == TeamRole::Owner,
                })
            })
            .collect())
    }

    /// `syncRemoteDirectory(serverId, members, { keepOwner })`: the stored members follow the account directory;
    /// the remote sessions whose member or role changed close. Returns the closed session ids.
    pub fn sync_remote_directory(
        &mut self,
        server_id: &str,
        remote_members: &[RemoteDirectoryMember],
        keep_owner: bool,
    ) -> Result<DirectorySync> {
        let host = self.host()?;
        if host.server_id != server_id {
            return Err(StoreError::new(MSG_SERVER_NOT_ACTIVE));
        }
        let mut closed = Vec::new();
        let mut without_access = Vec::new();
        let mut newly_removed = Vec::new();
        let active_before: Vec<String> =
            host.members.iter().filter(|member| !member.disabled).map(|member| member.id.clone()).collect();
        self.commit(|store| {
            let host = store.host_mut()?;
            let remote_owner = remote_members.iter().find(|member| member.role == TeamRole::Owner);
            let local_owner = host.members.iter().position(|member| member.role == TeamRole::Owner);
            if !keep_owner
                && let (Some(remote_owner), Some(local_owner)) = (remote_owner, local_owner)
                && remote_owner.membership_id != host.members[local_owner].id
            {
                if host.members.iter().any(|member| member.id == remote_owner.membership_id) {
                    return Err(StoreError::new(MSG_OWNER_MEMBERSHIP_CONFLICT));
                }
                let previous = std::mem::replace(&mut host.members[local_owner].id, remote_owner.membership_id.clone());
                for session in &mut host.sessions {
                    if session.member_id == previous {
                        session.member_id = remote_owner.membership_id.clone();
                    }
                }
            }
            for remote in remote_members {
                if keep_owner && remote.role == TeamRole::Owner {
                    continue;
                }
                let email = normalize_email(&remote.email)?;
                match host.members.iter().position(|member| member.id == remote.membership_id) {
                    None => {
                        if remote.role == TeamRole::Owner {
                            return Err(StoreError::new(MSG_OWNER_IDENTITY_MISMATCH));
                        }
                        let name = normalize_name(remote.name.as_deref())?;
                        let avatar_url = normalize_avatar_url(remote.avatar_url.as_deref())?;
                        host.members.push(StoredMember {
                            id: remote.membership_id.clone(),
                            username: email.clone(),
                            email: Some(email),
                            name,
                            avatar_url,
                            chat_color: valid_color(&remote.chat_color).map(|c| Value::String(c.to_string())),
                            role: remote.role,
                            disabled: !remote.active,
                            created_at: iso_from_ms(remote.created_at as i64),
                            account_id: None,
                            password_salt: None,
                            password_hash: None,
                            extra: remote.rejoined_at.map(|at| (REJOINED_AT.to_string(), json!(at))).into_iter().collect(),
                        });
                    }
                    Some(index) => {
                        let name = normalize_name(remote.name.as_deref())?;
                        let avatar_url = normalize_avatar_url(remote.avatar_url.as_deref())?;
                        let member = &mut host.members[index];
                        if let Some(at) = remote.rejoined_at
                            && member.extra.get(REJOINED_AT).and_then(Value::as_f64) != Some(at)
                        {
                            member.extra.insert(REJOINED_AT.to_string(), json!(at));
                            if member.role != TeamRole::Owner && !member.disabled {
                                without_access.push(member.id.clone());
                                newly_removed.push(member.id.clone());
                            }
                        }
                        member.username = email.clone();
                        member.email = Some(email);
                        member.name = name;
                        member.avatar_url = avatar_url;
                        apply_chat_color(member, &remote.chat_color);
                        member.role = remote.role;
                        member.disabled = !remote.active;
                    }
                }
            }
            for member in &mut host.members {
                if member.role != TeamRole::Owner && !remote_members.iter().any(|r| r.membership_id == member.id) {
                    member.disabled = true;
                }
                if member.role != TeamRole::Owner && member.disabled {
                    if !without_access.contains(&member.id) {
                        without_access.push(member.id.clone());
                    }
                    if active_before.contains(&member.id) && !newly_removed.contains(&member.id) {
                        newly_removed.push(member.id.clone());
                    }
                }
            }
            let active_roles: Vec<(&str, TeamRole)> = remote_members
                .iter()
                .filter(|member| member.active)
                .map(|member| (member.membership_id.as_str(), member.role))
                .collect();
            let stored: Vec<StoredMember> = host.members.clone();
            let mut order: Vec<(String, u64)> =
                store.remote_sessions.iter().map(|(hash, session)| (hash.clone(), session.sequence)).collect();
            order.sort_by_key(|(_, sequence)| *sequence);
            for (hash, _) in order {
                let Some(session) = store.remote_sessions.get_mut(&hash) else { continue };
                let role = active_roles.iter().rev().find(|(id, _)| *id == session.member.id).map(|(_, role)| *role);
                if role == Some(session.member.role) {
                    if let Some(member) = stored.iter().find(|member| member.id == session.member.id) {
                        session.member = MemberSummary { role: session.member.role, disabled: false, ..public_member(member) };
                    }
                    continue;
                }
                closed.push(session.session_id.clone());
                store.remote_sessions.remove(&hash);
            }
            Ok(())
        })?;
        Ok(DirectorySync { closed, without_access, newly_removed })
    }

    /// `transferOwnership(serverId, user)`: the host of `server_id` gets the account as its owner (a member of the
    /// account takes the owner's place). Returns the closed remote session ids.
    pub fn transfer_ownership(&mut self, server_id: &str, user: &CentralUser) -> Result<Vec<String>> {
        let index = self.file.hosts.iter().position(|host| host.server_id == server_id);
        let Some(index) = index.filter(|index| owner_of(&self.file.hosts[*index]).is_some()) else {
            return Err(StoreError::new(MSG_SERVER_NOT_ACTIVE));
        };
        let email = normalize_email(&user.email)?;
        let name = normalize_name(user.name.as_deref());
        let avatar_url = normalize_avatar_url(user.avatar_url.as_deref());
        let active = self.state == Some(index);
        let mut closed = Vec::new();
        let saved = self.commit(|store| {
            let host = &mut store.file.hosts[index];
            let previous_owner_id =
                owner_of(host).map(|owner| owner.id.clone()).ok_or_else(|| StoreError::new(MSG_SERVER_NOT_ACTIVE))?;
            let joined = host
                .members
                .iter()
                .position(|member| {
                    member.role != TeamRole::Owner
                        && (member.account_id.as_deref() == Some(user.id.as_str())
                            || member.email.as_deref() == Some(email.as_str()))
                })
                .map(|position| host.members.remove(position));
            let joined_id = joined.as_ref().map(|member| member.id.clone());
            let owner_id = joined_id.clone().unwrap_or_else(|| previous_owner_id.clone());
            host.sessions.retain(|session| {
                session.member_id != previous_owner_id && Some(&session.member_id) != joined_id.as_ref()
            });
            let owner = host
                .members
                .iter_mut()
                .find(|member| member.role == TeamRole::Owner)
                .ok_or_else(|| StoreError::new(MSG_SERVER_NOT_ACTIVE))?;
            owner.password_salt = None;
            owner.password_hash = None;
            owner.id = owner_id;
            owner.account_id = Some(user.id.clone());
            owner.email = Some(email.clone());
            owner.username = email.clone();
            owner.name = name.clone()?;
            owner.avatar_url = avatar_url.clone()?;
            apply_chat_color(owner, &user.chat_color);
            owner.disabled = false;
            store.file.active_account_id = Some(user.id.clone());
            if active {
                let mut order: Vec<(String, u64, String, String)> = store
                    .remote_sessions
                    .iter()
                    .map(|(hash, s)| (hash.clone(), s.sequence, s.member.id.clone(), s.session_id.clone()))
                    .collect();
                order.sort_by_key(|(_, sequence, _, _)| *sequence);
                for (hash, _, member_id, session_id) in order {
                    if member_id != previous_owner_id && Some(&member_id) != joined_id.as_ref() {
                        continue;
                    }
                    store.remote_sessions.remove(&hash);
                    closed.push(session_id);
                }
            }
            Ok(())
        });
        saved.map(|()| closed)
    }

    /// `resolveLogo()`: the logo file of the active host.
    pub fn resolve_logo(&self) -> Option<LogoFile> {
        let logo = self.host().ok()?.server_logo.as_ref()?;
        let version = logo.get("version")?.as_str()?.to_string();
        let mime_type = logo.get("mimeType")?.as_str()?.to_string();
        let extension = avatar_file_extension(&mime_type)?;
        let root = self.assets.logo_root.as_ref()?;
        Some(LogoFile { path: root.join(format!("{version}.{extension}")), mime_type, version })
    }

    /// `#writeLogoEffect(image)`: a new logo file (`<version>.<ext>`, a new random version) in the logo folder.
    fn write_logo(&self, image: &AvatarImage) -> Result<Value> {
        if !is_valid_avatar_image(&image.mime_type, &image.bytes) {
            return Err(StoreError::new(MSG_LOGO_INVALID));
        }
        let extension = avatar_file_extension(&image.mime_type).unwrap_or("png");
        let root = self.assets.logo_root.as_ref().ok_or_else(|| StoreError::new(MSG_LOGO_INVALID))?;
        let version = uuid::Uuid::new_v4().to_string();
        let target = root.join(format!("{version}.{extension}"));
        super::write_file_atomically(&target, &image.bytes).map_err(|error| StoreError::io(&error))?;
        Ok(json!({ "version": version, "mimeType": image.mime_type }))
    }

    /// `#removeLogoEffect(logo)`; failures are ignored as in every TypeScript caller.
    fn remove_logo(&self, logo: &Value) {
        let (Some(version), Some(extension), Some(root)) = (
            logo.get("version").and_then(Value::as_str),
            logo.get("mimeType").and_then(Value::as_str).and_then(avatar_file_extension),
            self.assets.logo_root.as_ref(),
        ) else {
            return;
        };
        let _ = std::fs::remove_file(root.join(format!("{version}.{extension}")));
    }

    /// The identity fingerprint of the active host (for the mobile connect host).
    pub fn identity_fingerprint(&self) -> Option<String> {
        self.host().ok().map(|host| fingerprint(&host.public_key))
    }
}

/// `hostKeyHandoverStatement(handover)`: `JSON.stringify(["codebot-host-key-handover-v1", hostId, issuedAt,
/// previousPublicKey, publicKey])`.
/// One copy: `crate::client::host_key_handover::statement`.
pub fn host_key_handover_statement(host_id: &str, issued_at: i64, previous_public_key: &str, public_key: &str) -> String {
    crate::client::host_key_handover::statement(host_id, issued_at as f64, previous_public_key, public_key)
}

/// `#consumeInvite(invite)`: a permanent invitation counts one more use, another one is used up.
fn consume_invite(host: &mut StoredTeam, index: usize, now_iso: String) {
    let invite = &mut host.invites[index];
    if invite.permanent == Some(true) {
        invite.use_count = Some(invite.use_count.unwrap_or(0) + 1);
    } else {
        invite.used_at = Some(now_iso);
    }
}
