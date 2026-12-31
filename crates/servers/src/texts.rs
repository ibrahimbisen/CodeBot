//! The English texts of the i18n catalog (`packages/i18n/src/messages/en`) that the main process of Electron puts in
//! its errors and connection issues (`sourceText(key, values)`). The test `texts_match_the_catalog` reads the catalog
//! files and checks every entry; `every_used_key_has_a_text` checks that each key this crate uses is in the table.

/// `(key, English text)`.
pub const TEXTS: &[(&str, &str)] = &[
    ("error.backend.browserDropOtherComputer", "The page is on another computer. Attach the files to a message and ask the agent to put them on the page."),
    ("error.backend.browserFilesTooLarge", "These files are larger than 1 GB together. Send them in smaller groups."),
    ("error.backend.browserFolderOtherComputer", "A folder cannot go to a page on another computer. Attach its files to a message and ask the agent to put them on the page."),
    ("error.backend.browserHttpSignInUnsupported", "This remote host cannot take a site sign-in."),
    ("error.backend.browserNavigateUnsupported", "This remote host does not support address-bar navigation in an existing tab."),
    ("error.backend.browserPermissionsUnsupported", "This remote host cannot answer location requests."),
    ("error.backend.browserStopUnsupported", "This remote host cannot stop a page load."),
    ("error.backend.browserTeachUnsupported", "This remote host does not support the recording of a task."),
    ("error.backend.browserUserControlUnsupported", "This remote host does not support taking control of a browser tab."),
    ("error.backend.browserViewEnded", "The live view of this page ended."),
    ("error.backend.browserViewFailed", "The live view of this page failed."),
    ("error.backend.browserViewUnsupported", "CodeBot on the other computer is too old to show its browser here. Update CodeBot on that computer."),
    ("error.remote.channelNotOpen", "The WebRTC channel is not open."),
    ("error.remote.connectionServiceUnreachable", "This computer cannot reach the CodeBot connection service. Check its internet connection. CodeBot connects again automatically."),
    ("error.remote.eventGap", "The host event sequence has a gap."),
    ("error.remote.hostDisconnected", "The connection to the server was lost. Check whether the action finished, then try again."),
    ("error.remote.hostKeyMissing", "CodeBot cannot verify this server because its security key is missing or changed. Ask the server owner to check the server."),
    ("error.remote.iceFailed", "A direct connection to the host could not be made. A firewall, VPN or proxy can block it."),
    ("error.remote.lockedAccessUnsupported", "This computer cannot give remote desktop access while it is locked."),
    ("error.remote.malformedKnownEvent", "The host returned a malformed known event."),
    ("error.remote.ownerCannotLeave", "The owner cannot leave this host."),
    ("error.remote.ownerOnlyRemove", "Only the owner can remove this server."),
    ("error.remote.requestFailed", "The remote request failed."),
    ("error.remote.requestTimeout", "The remote request timed out."),
    ("error.remote.serverAnswerTimeout", "The server did not answer in time. CodeBot connects again automatically."),
    ("error.remote.signInConnectionClosed", "The connection to the server closed during sign-in. If this continues, make sure that the date and time are correct on the server and on this device."),
    ("error.chat.guestSelf", "This is your own email address."),
    ("error.chat.inviteTakenBack", "This invitation was taken back."),
    ("error.chat.inviteAccountChanged", "You use another account now. Open the invitation again."),
    ("error.attachment.emptyFile", "{name} is empty or CodeBot cannot read it. Save the file again, then attach it again."),
    ("error.attachment.namedFileTooLarge", "{name} is larger than the 100 MB limit."),
    ("error.attachment.previewTooLarge", "The file exceeds the 100 MB limit."),
    ("error.attachment.tooMany", "Choose at most {limit} files."),
    ("error.host.borrowOwnersUnknown", "CodeBot cannot read the file codebot-host-borrow-v1.json in its data folder. This file keeps the owner of each added account, so CodeBot does not use the added accounts now. Put the file back from a backup, or move it away if no other person uses this computer. Then start CodeBot again."),
    ("error.host.borrowAccountNotYours", "This account is not yours, so you cannot remove it."),
    ("error.host.borrowUnsupported", "This server cannot share its computer yet. Update the server."),
    ("error.host.memberNotFound", "The remote member does not exist."),
    ("error.import.exportChanged", "The export changed after it was checked. Choose it again."),
    ("error.remote.appInBackground", "The app is in the background."),
    ("error.remote.appUpdateRequired", "Update this CodeBot app before connecting to the host."),
    ("error.remote.binaryEvent", "The host sent a binary event."),
    ("error.remote.connectionCancelled", "The remote connection was cancelled."),
    ("error.remote.controlDeclined", "The person at this computer did not allow remote control."),
    ("error.remote.connectionNotStarted", "CodeBot could not start the connection to this server. If this continues, quit CodeBot and open it again."),
    ("error.remote.connectionStepFailed", "Could not complete this connection step."),
    ("error.remote.desktopSetupHostUpdate", "Update CodeBot on the host to check remote desktop setup."),
    ("error.remote.desktopTestHostUpdate", "Update CodeBot on the host to test remote desktop setup."),
    ("error.remote.directoryTimeout", "The CodeBot service did not answer in time. Try again."),
    ("error.remote.emailDeliveryUnavailable", "Email delivery is unavailable."),
    ("error.remote.eventsUnavailable", "Remote events are unavailable."),
    ("error.remote.eventTooLarge", "The host event was too large."),
    ("error.remote.hostBusy", "The host is busy with another connection. Try again in a moment."),
    ("error.remote.hostOffline", "The host is offline."),
    ("error.remote.hostRefused", "The host refused the request ({status})."),
    ("error.remote.hostUnreachable", "The host is not reachable."),
    ("error.remote.identityNotVerified", "The server identity could not be verified."),
    ("error.remote.invalidCompatibility", "The host returned invalid compatibility information."),
    ("error.remote.invalidData", "The host returned invalid data."),
    ("error.remote.invalidJson", "The host returned invalid JSON."),
    ("error.remote.invalidKnownEvent", "The host returned an invalid known event."),
    ("error.remote.inviteAcceptedOtherHost", "The account service accepted a different host."),
    ("error.remote.inviteHostMismatch", "The invitation host does not match its token."),
    ("error.remote.inviteIdentityChanged", "The invitation host identity changed while it was accepted."),
    ("error.remote.inviteIdentityMismatch", "The invitation host identity does not match its token."),
    ("error.remote.inviteNeedsConnection", "The host must connect once before it can create invitations."),
    ("error.remote.inviteOtherService", "This invitation belongs to another CodeBot service."),
    ("error.remote.localServerRemove", "The local server cannot be removed."),
    ("error.remote.mobileUpdateRequired", "Update CodeBot Mobile or the desktop app before connecting."),
    ("error.remote.operationFailed", "The remote operation failed."),
    ("error.remote.permanentInviteUnsupported", "This server connection does not support permanent invitation links."),
    ("error.remote.requestFailedStatus", "Remote server request failed ({status})."),
    ("error.remote.selfHostedInviteNoEmail", "An invitation from a self-hosted account service cannot be sent by email. Copy the link."),
    ("error.remote.serverListUnreadable", "The remote server list is not in a format this version can read."),
    ("error.remote.serverNotFound", "Remote server not found."),
    ("error.remote.serverNotLoaded", "CodeBot could not load the server. Try again."),
    ("error.remote.signalInvalidMessage", "Signal returned an invalid message."),
    ("error.remote.signalPermissionDenied", "Your account does not have access to this host. Ask the owner for access."),
    ("error.remote.signalRateLimited", "Too many connection attempts. CodeBot tries again in {seconds} seconds."),
    ("error.remote.signInAgain", "Sign in again."),
    ("error.remote.signInToHostAgain", "Sign in to this host again."),
    ("error.remote.ticketInvalidOrExpired", "Remote ticket is invalid or expired."),
    ("error.remote.unsafeData", "The host returned data that this app could not safely use."),
    ("error.remote.viewerProxyUnavailable", "The local remote viewer proxy is unavailable."),
    ("error.remote.webRtcUnavailable", "The WebRTC transport is unavailable."),
    ("error.team.agentNotificationLevelsUnsupported", "This server cannot keep your own notification level for each agent. Update CodeBot on the computer that runs it."),
    ("error.team.agentSettingsUnsupported", "Agent settings are not supported by this connection."),
    ("error.team.avatarType", "Choose a PNG, JPEG, or WebP image."),
    ("error.team.channelPictureUnsupported", "Channel pictures are not supported by this connection."),
    ("error.team.hostUpdateRequired", "Update CodeBot on the host before connecting."),
    ("error.team.ownerTransferUnsupported", "Transferring ownership is not supported by this server."),
    ("error.team.serverSafeMode", "This server is in safe mode because CodeBot on it does not start."),
    ("error.team.serverSafeModeNewerDatabase", "CodeBot {version} on this server cannot open its data, because a newer CodeBot version saved it. A newer CodeBot release on the server fixes this."),
    ("error.team.serverSafeModeStartFailed", "CodeBot {version} on this server stopped after it failed to start many times. A newer CodeBot release on the server fixes this."),
    ("error.auth.signInFirst", "Sign in to CodeBot first."),
    ("error.app.macSecureStorageUnavailable", "macOS secure storage is unavailable."),
    ("error.app.notReady", "CodeBot is not ready."),
    ("error.app.finishLocalTest", "Finish the local test before switching displays."),
];

/// `sourceText(key)`: the text, or the key itself when the catalog has no such key (as `createTranslate`).
pub fn text(key: &str) -> String {
    TEXTS.iter().find(|(name, _)| *name == key).map_or_else(|| key.to_string(), |(_, text)| (*text).to_string())
}

/// `sourceText(key, values)`: every `{name}` with a value is replaced (`interpolate`); other placeholders stay.
pub fn format_text(key: &str, values: &[(&str, &str)]) -> String {
    let template = text(key);
    let mut out = String::with_capacity(template.len());
    let mut rest = template.as_str();
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let close = after.find('}');
        let name = close.map(|close| &after[..close]);
        match name.filter(|name| !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')) {
            Some(name) => {
                match values.iter().find(|(key, _)| *key == name) {
                    Some((_, value)) => out.push_str(value),
                    None => {
                        out.push('{');
                        out.push_str(name);
                        out.push('}');
                    }
                }
                rest = &after[name.len() + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    fn repository() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn files(folder: &Path, extension: &str, into: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(folder).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                files(&path, extension, into);
            } else if path.extension().is_some_and(|e| e == extension) {
                into.push(path);
            }
        }
    }

    fn catalog() -> HashMap<String, String> {
        let pattern = regex::Regex::new(r#""((?:error|status)\.[A-Za-z0-9_.]+)":\s*("(?:[^"\\]|\\.)*")"#).unwrap();
        let mut paths = Vec::new();
        files(&repository().join("packages/i18n/src/messages/en"), "ts", &mut paths);
        let mut texts = HashMap::new();
        for path in paths {
            let source = std::fs::read_to_string(&path).unwrap();
            for captures in pattern.captures_iter(&source) {
                let text: String = serde_json::from_str(&captures[2]).unwrap();
                texts.insert(captures[1].to_string(), text);
            }
        }
        texts
    }

    #[test]
    fn texts_match_the_catalog() {
        let catalog = catalog();
        for (key, text) in TEXTS {
            assert_eq!(catalog.get(*key).map(String::as_str), Some(*text), "{key}");
        }
    }

    #[test]
    fn every_used_key_has_a_text() {
        let pattern = regex::Regex::new(r#"(?:text|format_text|Failure::text)\(\s*"((?:error|status)\.[A-Za-z0-9_.]+)""#).unwrap();
        let mut paths = Vec::new();
        files(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), "rs", &mut paths);
        for path in paths.into_iter().filter(|path| !path.ends_with("texts.rs")) {
            let source = std::fs::read_to_string(&path).unwrap();
            for captures in pattern.captures_iter(&source) {
                assert!(TEXTS.iter().any(|(key, _)| *key == &captures[1]), "{}: {}", path.display(), &captures[1]);
            }
        }
    }

    #[test]
    fn placeholders_are_replaced() {
        assert_eq!(format_text("error.remote.requestFailedStatus", &[("status", "503")]), "Remote server request failed (503).");
        assert_eq!(text("error.remote.serverNotFound"), "Remote server not found.");
        assert_eq!(text("error.unknown.key"), "error.unknown.key");
    }
}
