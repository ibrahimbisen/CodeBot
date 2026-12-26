//! What the Windows service for access before sign-in adds to the shared host (`codebot_preboot_host`): the screen
//! and the input are the secure desktop of the lock screen part, so nothing exists here once somebody signs in.
pub mod screen;

use codebot_preboot_host::Provision;

/// The setup file of the host. The account service must be the built-in one: a changed file must not send the host
/// credential elsewhere, or take client tickets from another signer.
pub fn provision(bytes: &[u8]) -> Result<Provision, String> {
    let provision = Provision::parse(bytes)?;
    if provision.account_url != codebot_account::settings::DEFAULT_URL {
        return Err("The setup file names another account service.".to_string());
    }
    Ok(provision)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn file(url: &str) -> Vec<u8> {
        let owner = json!({ "id": "m1", "username": "me", "role": "owner", "createdAt": "x", "accountId": "u1" });
        let team = json!({ "version": 1, "serverId": "h1", "serverName": "PC", "publicKey": "P", "privateKey": "K",
            "members": [owner], "invites": [], "sessions": [] });
        json!({ "version": 1, "accountUrl": url, "hostId": "h1", "machineToken": "t",
            "team": { "version": 2, "activeAccountId": "u1", "hosts": [team] } })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn only_the_built_in_account_service_is_accepted() {
        let good = file(codebot_account::settings::DEFAULT_URL);
        assert!(provision(&good).is_ok());
        assert!(codebot_lock_screen::before_sign_in::stamp(&good).is_some(), "the service of the system reads the same file");
        assert!(provision(&file("https://account.example")).is_err());
    }
}
