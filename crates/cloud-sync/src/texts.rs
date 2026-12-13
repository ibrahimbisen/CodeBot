pub const CLOUD_SYNC_ADDRESS_INVALID: &str = "Enter a valid https address of the Cloud Sync server.";
pub const CLOUD_SYNC_UNREACHABLE: &str = "CodeBot cannot reach the Cloud Sync server.";
pub const CLOUD_SYNC_UNEXPECTED_ANSWER: &str = "The Cloud Sync server sent an unexpected answer.";
pub const CLOUD_SYNC_SIGN_IN_EXPIRED: &str = "The Cloud Sync sign-in expired. Sign in again.";
pub const CLOUD_SYNC_SIGN_IN_REFUSED: &str = "The Cloud Sync server refused the sign-in.";
pub const CLOUD_SYNC_FILE_UNREADABLE: &str = "The Cloud Sync sign-in file is unreadable. Sign in again.";
pub const CLOUD_SYNC_REVOKE_FAILED: &str = "You are signed out here, but the server did not remove the app password. Remove it in the security settings of the server.";
pub const SECRET_STORAGE_UNAVAILABLE: &str = "System secret storage is unavailable.";
pub const APP_NOT_READY: &str = "CodeBot is not ready.";

pub const SHARE_SIGNED_OUT: &str = "Sign in to Cloud Sync to share live pages.";
pub const SHARE_UNAUTHORIZED: &str = "The Cloud Sync sign-in is no longer valid. Sign in again to share live pages.";
pub const SHARE_UNREACHABLE: &str = "CodeBot cannot reach the Cloud Sync server for sharing. Try again.";
pub const SHARE_UNEXPECTED_ANSWER: &str = "The Cloud Sync server sent an unexpected answer about sharing.";
pub const SHARE_REFUSED: &str = "The Cloud Sync server refused this sharing request.";
pub const SHARE_NOT_ALLOWED: &str = "You may not share this live page. Ask its owner.";
pub const SHARE_EDIT_NOT_ALLOWED: &str = "You may not let others edit this live page, because you can only view it.";
pub const SHARE_PAGE_MISSING: &str = "This live page is no longer on the Cloud Sync server.";
pub const SHARE_PERSON_MISSING: &str = "The Cloud Sync server cannot share with this person or group.";
pub const SHARE_ALREADY_SHARED: &str = "This person or group already has access to the live page.";
pub const SHARE_MISSING: &str = "This access to the live page no longer exists.";
pub const SHARE_NOT_CHANGEABLE: &str = "You may not change this access to the live page.";

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog(file: &str) -> String {
        let path = format!("{}/../../packages/i18n/src/messages/en/error/{file}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(path).unwrap().split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn the_texts_are_those_of_the_app() {
        for (file, key, text) in [
            ("cloudSync.ts", "error.cloudSync.addressInvalid", CLOUD_SYNC_ADDRESS_INVALID),
            ("cloudSync.ts", "error.cloudSync.unreachable", CLOUD_SYNC_UNREACHABLE),
            ("cloudSync.ts", "error.cloudSync.unexpectedAnswer", CLOUD_SYNC_UNEXPECTED_ANSWER),
            ("cloudSync.ts", "error.cloudSync.signInExpired", CLOUD_SYNC_SIGN_IN_EXPIRED),
            ("cloudSync.ts", "error.cloudSync.signInRefused", CLOUD_SYNC_SIGN_IN_REFUSED),
            ("cloudSync.ts", "error.cloudSync.fileUnreadable", CLOUD_SYNC_FILE_UNREADABLE),
            ("cloudSync.ts", "error.cloudSync.revokeFailed", CLOUD_SYNC_REVOKE_FAILED),
            ("app.ts", "error.app.secretStorageUnavailable", SECRET_STORAGE_UNAVAILABLE),
            ("app.ts", "error.app.notReady", APP_NOT_READY),
            ("livePageShare.ts", "error.livePageShare.signedOut", SHARE_SIGNED_OUT),
            ("livePageShare.ts", "error.livePageShare.unauthorized", SHARE_UNAUTHORIZED),
            ("livePageShare.ts", "error.livePageShare.unreachable", SHARE_UNREACHABLE),
            ("livePageShare.ts", "error.livePageShare.unexpectedAnswer", SHARE_UNEXPECTED_ANSWER),
            ("livePageShare.ts", "error.livePageShare.refused", SHARE_REFUSED),
            ("livePageShare.ts", "error.livePageShare.notAllowed", SHARE_NOT_ALLOWED),
            ("livePageShare.ts", "error.livePageShare.editNotAllowed", SHARE_EDIT_NOT_ALLOWED),
            ("livePageShare.ts", "error.livePageShare.pageMissing", SHARE_PAGE_MISSING),
            ("livePageShare.ts", "error.livePageShare.personMissing", SHARE_PERSON_MISSING),
            ("livePageShare.ts", "error.livePageShare.alreadyShared", SHARE_ALREADY_SHARED),
            ("livePageShare.ts", "error.livePageShare.shareMissing", SHARE_MISSING),
            ("livePageShare.ts", "error.livePageShare.notChangeable", SHARE_NOT_CHANGEABLE),
        ] {
            assert!(catalog(file).contains(&format!("\"{key}\": \"{text}\"")), "{key}");
        }
    }
}
