import { defineMessages } from "../../../message";

export const messages = defineMessages("error.app", {
  "error.app.externalLinkProtocol": "Only HTTP(S) links can open in the external browser.",
  "error.app.notificationsUnsupported": "This system does not support desktop notifications.",
  "error.app.notificationSettingsMissing": "This system has no notification settings page.",
  "error.app.dockFull": "The dock is full. Remove an agent to add this one.",
  "error.app.dockSeatGone": "This agent or channel is not available now. Try again.",
  "error.app.dockServerChanged": "The dock shows another server now. Try again.",
  "error.app.notReady": "CodeBot is not ready.",
  "error.app.macSecureStorageUnavailable": "macOS secure storage is unavailable.",
  "error.app.secretStorageUnavailable": "System secret storage is unavailable.",
  "error.app.memoryUsageUnavailable": "This version of CodeBot cannot read its memory use.",
  "error.app.remoteIdentityUnavailable": "The remote host identity is unavailable.",
  "error.app.iceServersMissing": "Remote Signal has not supplied ICE servers yet.",
  "error.app.finishLocalTest": "Finish the local test before switching displays.",
});
