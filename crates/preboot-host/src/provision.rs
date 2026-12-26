//! What the helper needs to be reachable as this computer, and nothing more: the address of the account service, the
//! host credential of this one computer (it gets Signal tickets and nothing of the account), and a team file with the
//! computer's key and its owner only. There is no account session and no password in it.

use codebot_team::auth::TeamRole;
use codebot_team::store::{StoredMember, StoredTeam, StoredTeamFile};
use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Provision {
    pub version: u32,
    pub account_url: String,
    pub host_id: String,
    pub machine_token: String,
    #[serde(default)]
    pub private_network: bool,
    pub team: StoredTeamFile,
}

/// Without the secrets, so that a `{:?}` in a log cannot show them.
impl std::fmt::Debug for Provision {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Provision").field("host_id", &self.host_id).finish_non_exhaustive()
    }
}

/// HTTPS, or HTTP to this computer (development and tests).
fn safe_url(text: &str) -> bool {
    url::Url::parse(text).is_ok_and(|url| {
        url.scheme() == "https" || (url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "localhost")))
    })
}

impl Provision {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        // The text of a parse error can quote the file, so it is not passed on.
        let provision: Self = serde_json::from_slice(bytes).map_err(|_| "The setup file is damaged.".to_string())?;
        provision.check()?;
        Ok(provision)
    }

    pub fn check(&self) -> Result<(), String> {
        let refused = |what: &str| Err(format!("The setup file is not valid: {what}."));
        if self.version != VERSION {
            return refused("it is of another version");
        }
        if !safe_url(&self.account_url) {
            return refused("the account service address is not HTTPS");
        }
        if self.host_id.is_empty() || self.machine_token.is_empty() {
            return refused("the computer's credential is missing");
        }
        let [team] = self.team.hosts.as_slice() else { return refused("it must hold one computer") };
        if team.server_id != self.host_id || team.private_key.is_empty() {
            return refused("the computer's identity does not match");
        }
        let [owner] = team.members.as_slice() else { return refused("it must hold the owner only") };
        if owner.role != TeamRole::Owner || owner.disabled || owner.account_id.as_deref().is_none_or(str::is_empty) {
            return refused("the member is not the owner");
        }
        if self.team.active_account_id != owner.account_id {
            return refused("the account does not match");
        }
        if !team.invites.is_empty() || !team.sessions.is_empty() || owner.password_hash.is_some() {
            return refused("it holds more than the owner");
        }
        Ok(())
    }

    pub fn team_host(&self) -> Option<&StoredTeam> {
        self.team.hosts.first()
    }

    pub fn owner(&self) -> Option<&StoredMember> {
        self.team_host().and_then(|team| team.members.first())
    }
}
