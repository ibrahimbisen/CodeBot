//! The English source texts the messaging app uses (packages/i18n/src/messages/en), and its fixed English texts.
//! `tests/parity.rs` checks each against `sourceText` of the recorded TypeScript.

/// `error.app.notReady`.
pub const NOT_READY: &str = "CodeBot is not ready.";
/// `error.messaging.notConnected`.
pub const SLACK_NOT_CONNECTED: &str = "This Slack workspace is not connected.";
/// `error.messaging.discordNotConnected`.
pub const DISCORD_NOT_CONNECTED: &str = "This Discord server is not connected.";
/// `error.messaging.telegramNotConnected`.
pub const TELEGRAM_NOT_CONNECTED: &str = "This Telegram chat is not connected.";
/// `error.messaging.whatsappNotConnected`.
pub const WHATSAPP_NOT_CONNECTED: &str = "This WhatsApp number is not connected.";
/// `error.messaging.unsupported`.
pub const SLACK_UNSUPPORTED: &str = "This computer cannot connect to Slack.";
/// `error.messaging.discordUnsupported`.
pub const DISCORD_UNSUPPORTED: &str = "This computer cannot connect to Discord.";
/// `error.messaging.telegramUnsupported`.
pub const TELEGRAM_UNSUPPORTED: &str = "This computer cannot connect to Telegram.";
/// `error.messaging.whatsappUnsupported`.
pub const WHATSAPP_UNSUPPORTED: &str = "This computer cannot connect to WhatsApp.";
/// `error.messaging.relayUnavailable`.
pub const SLACK_RELAY_UNAVAILABLE: &str =
    "CodeBot cannot receive Slack events on this computer. Sign in, give this computer a name, and try again.";
/// `error.messaging.discordRelayUnavailable`.
pub const DISCORD_RELAY_UNAVAILABLE: &str =
    "CodeBot cannot receive Discord events on this computer. Sign in, give this computer a name, and try again.";
/// `error.messaging.discordRolesUnsupported`.
pub const DISCORD_ROLES_UNSUPPORTED: &str = "CodeBot cannot list Discord roles yet. Try again later.";
/// `error.messaging.telegramRelayUnavailable`.
pub const TELEGRAM_RELAY_UNAVAILABLE: &str =
    "CodeBot cannot reach Telegram on this computer. Sign in, give this computer a name, and try again.";
/// `error.messaging.telegramRelayUnreachable`.
pub const TELEGRAM_RELAY_UNREACHABLE: &str = "CodeBot cannot connect to its service from this computer. Check the internet connection, VPN, proxy, or firewall, and try again.";
/// `error.messaging.telegramServiceUnavailable`.
pub const TELEGRAM_SERVICE_UNAVAILABLE: &str = "CodeBot cannot connect Telegram now. Try again later.";
/// `error.provider.credentialFileTooLarge`.
pub const CREDENTIAL_FILE_TOO_LARGE: &str = "The provider credential file is too large.";
/// `error.provider.credentialFileUnreadable`.
pub const CREDENTIAL_FILE_UNREADABLE: &str = "The provider credential file is unreadable.";
/// `status.messaging.integrationsSection`.
pub const INTEGRATIONS_SECTION: &str = "Integrations";
/// `status.messaging.telegramLinked` (`{bot}`).
pub const TELEGRAM_LINKED: &str =
    "CodeBot is connected to this chat. Mention {bot} or reply to a message of CodeBot to ask the agents.";

/// `error.team.connectorsUnsupported`: the remote server has no connectors routes.
pub const CONNECTORS_UNSUPPORTED: &str =
    "Connections do not work on a joined server yet. Manage them on the computer that runs the server.";
/// `error.team.discordAccessUnsupported`.
pub const DISCORD_ACCESS_UNSUPPORTED: &str = "This server cannot set Discord roles. Update CodeBot on it.";
/// `error.team.connectorPageRefused`: a remote server sent a page that is not a platform's install page.
pub const CONNECTOR_PAGE_REFUSED: &str = "The server sent a page that CodeBot does not open.";
/// `status.messaging.whatsappOrchestratorName`.
pub const WHATSAPP_ORCHESTRATOR_NAME: &str = "WhatsApp Orchestrator";
/// `status.messaging.whatsappOrchestratorTitle`.
pub const WHATSAPP_ORCHESTRATOR_TITLE: &str = "Answers in WhatsApp and asks the team";

/// `parse*Input` of messaging-inputs.ts.
pub const INVALID_REQUEST: &str = "A messaging request is invalid.";
/// The answer of a channel whose task ended without an answer (it panicked): the log line of `#warn`.
pub const ACTION_FAILED: &str = "A messaging action failed.";
/// `MessagingDirectUnavailable` of `#requireDirect`.
pub const DIRECT_UNAVAILABLE: &str = "Direct mode is not on. It needs CODEBOT_RUST_MESSAGING=1.";
/// `MessagingDirectPlaceRequired` of `connectDirect`.
pub const DIRECT_PLACE_DISCORD: &str = "Pick the Discord server of the bot.";
pub const DIRECT_PLACE_TELEGRAM: &str = "Pick the Telegram chat of the bot. Write to the bot or add it to the group first.";
/// `The messaging credential store is not loaded.`
pub const CREDENTIALS_NOT_LOADED: &str = "The messaging credential store is not loaded.";

/// `status.messaging.telegramLinked` with the bot's name.
pub fn telegram_linked(bot: &str) -> String {
    TELEGRAM_LINKED.replace("{bot}", bot)
}
