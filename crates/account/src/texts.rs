//! The English texts (`sourceText(key)` of `@codebot/i18n`) that the account code shows or throws. The app is
//! English only, so each key has one text. A test compares every text with the catalog files.

pub const SERVICE_UNAVAILABLE: &str =
    "CodeBot could not reach the account service. Check that the API is running, then try again.";
pub const SIGN_IN_FIRST: &str = "Sign in to CodeBot first.";
pub const ACCOUNT_SERVICE_NOT_CONFIGURED: &str = "Enter the address of your account service first.";
pub const ACCOUNT_SERVICE_URL_INVALID: &str = "The account service address must start with https:// and have no path.";
pub const ACCOUNT_SERVICE_ADDRESS_INVALID: &str = "Enter only the server address, for example account.yourdomain.com.";
pub const ACCOUNT_SERVICE_NOT_FOUND: &str = "CodeBot can't reach this server. Check the address, then try again.";
pub const ACCOUNT_SERVICE_FIXED: &str =
    "The environment variable CODEBOT_AUTH_API_URL sets the account service. Remove it to change the address here.";
pub const SIGN_IN_FAILED: &str = "The sign-in did not finish. Try again.";
pub const SIGN_IN_CANCELLED: &str = "The sign-in was cancelled or refused.";
pub const SIGN_IN_TIMEOUT: &str = "The sign-in took too long. Start it again.";
pub const SIGN_IN_BROWSER_FAILED: &str = "CodeBot could not open your browser for the sign-in.";
pub const SIGN_IN_UNAVAILABLE: &str = "This CodeBot cannot open a browser for the sign-in.";
pub const SIGN_IN_REQUIRED: &str = "Sign in is required.";
pub const CHAT_COLOR_UNAVAILABLE: &str = "The account service does not support chat colors yet. Try again later.";
pub const ACCOUNT_CHANGED_DURING_REGISTER: &str =
    "The signed-in account changed while this server was being registered.";
pub const HOST_CREDENTIAL_UNAVAILABLE: &str = "The remote host credential is unavailable. Register the host again.";
pub const SERVICE_ERROR: &str = "The account service returned an error.";
pub const REMOTE_ACCESS_DENIED: &str =
    "You do not have access to this on the server. If the owner removed you, ask the owner for a new invitation.";
pub const SERVICE_UNREACHABLE: &str =
    "CodeBot could not reach the account service. Check your connection, then try again.";
pub const SERVICE_TIMEOUT: &str = "The account service did not answer in time. Try again.";
pub const COMPANY_SIGN_IN_FAILED: &str = "The company sign-in did not finish. Try again.";
pub const COMPANY_SIGN_IN_CANCELLED: &str = "The company sign-in was cancelled.";
pub const COMPANY_SIGN_IN_TIMEOUT: &str = "The company sign-in took too long. Open the sign-in page again.";
pub const COMPANY_SIGN_IN_REFUSED: &str = "The sign-in at your company was cancelled or refused.";
pub const COMPANY_SIGN_IN_DOMAIN_MISMATCH: &str =
    "The company account has an email at a domain that is not in the setup.";
pub const COMPANY_SIGN_IN_ACCOUNT_DISABLED: &str = "Your company turned off this account. Ask your administrator.";
pub const COMPANY_SIGN_IN_OFF: &str = "Company sign-in is off for this email.";
pub const COMPANY_SIGN_IN_EMAIL_MISSING: &str = "Your company account did not give a verified email address.";
pub const COMPANY_SIGN_IN_UNAVAILABLE: &str = "This CodeBot cannot open a browser for the company sign-in.";
pub const COMPANY_SIGN_IN_PROVIDER_REJECTED: &str = "The provider did not accept the client ID or secret.";
pub const COMPANY_SIGN_IN_TOKEN_INVALID: &str = "The provider gave a sign-in that CodeBot cannot check.";
pub const COMPANY_SIGN_IN_PROVIDER_UNREACHABLE: &str = "The company sign-in provider did not answer.";
pub const COMPANY_SIGN_IN_DOMAIN_TAKEN: &str = "One of these domains already signs in through another server.";
pub const COMPANY_SIGN_IN_NO_SERVER: &str = "Start this server before you set up company sign-in.";

pub const REDIRECT_BY_NAME: &str = "This address is not reachable by name.";
pub const REDIRECT_NOT_SIGN_IN: &str = "This address is not part of a sign-in.";
pub const REDIRECT_REFUSED: &str = "The sign-in was refused. Go back to CodeBot and try again.";
pub const REDIRECT_NO_SIGN_IN: &str =
    "This sign-in is no longer active. Go back to CodeBot and start the sign-in again.";
pub const REDIRECT_SIGNED_IN: &str = "CodeBot is signed in. You can close this window.";
pub const REDIRECT_NOT_SAVED: &str = "The sign-in did not finish. Go back to CodeBot to see why.";

pub const APP_NOT_READY: &str = "CodeBot is not ready.";
pub const MAC_SECURE_STORAGE_UNAVAILABLE: &str = "macOS secure storage is unavailable.";

pub const HOST_MOBILE_CONNECT_PUBLISH_FAILED: &str = "This CodeBot could not be published for Mobile Connect.";
pub const HOST_MOBILE_CONNECT_HOST_CHANGED: &str = "The Mobile Connect host changed. Try again.";
pub const HOST_MOBILE_CONNECT_HOST_MISMATCH: &str = "Your account has a different key for this server. Try again.";

pub const TEAM_LOGO_INVALID: &str = "Choose a valid PNG, JPEG, or WebP image up to 512 KB.";

/// `error.auth.networkBlocked` with `{host}`.
pub fn network_blocked(host: &str) -> String {
    format!(
        "A firewall or proxy on this network blocked CodeBot from reaching {host}. Ask your network administrator \
         to allow {host}, then try again."
    )
}

/// `error.auth.serviceStatus` with `{status}`.
pub fn service_status(status: u16) -> String {
    format!("The account service returned an error ({status}). Try again later.")
}

/// `companySignInErrorKey(code)` of `@codebot/contracts/company-sign-in`, as its text.
pub fn company_sign_in_error(code: &str) -> &'static str {
    match code {
        "cancelled" => COMPANY_SIGN_IN_CANCELLED,
        "timeout" => COMPANY_SIGN_IN_TIMEOUT,
        "company_provider_refused" => COMPANY_SIGN_IN_REFUSED,
        "company_email_domain_mismatch" => COMPANY_SIGN_IN_DOMAIN_MISMATCH,
        "company_account_disabled" => COMPANY_SIGN_IN_ACCOUNT_DISABLED,
        "company_sign_in_not_found" => COMPANY_SIGN_IN_OFF,
        "company_email_missing" => COMPANY_SIGN_IN_EMAIL_MISSING,
        "company_sign_in_unavailable" => COMPANY_SIGN_IN_UNAVAILABLE,
        "company_provider_rejected" => COMPANY_SIGN_IN_PROVIDER_REJECTED,
        "company_token_invalid" => COMPANY_SIGN_IN_TOKEN_INVALID,
        "company_provider_unreachable" => COMPANY_SIGN_IN_PROVIDER_UNREACHABLE,
        "company_domain_taken" => COMPANY_SIGN_IN_DOMAIN_TAKEN,
        _ => COMPANY_SIGN_IN_FAILED,
    }
}

/// `browserSignInErrorKey(code)` of `central-auth-manager.ts`, as its text.
pub fn browser_sign_in_error(code: &str) -> &'static str {
    match code {
        "timeout" => SIGN_IN_TIMEOUT,
        "access_denied" => SIGN_IN_CANCELLED,
        "browser_failed" | "listener_failed" => SIGN_IN_BROWSER_FAILED,
        _ => SIGN_IN_FAILED,
    }
}
