import { defineMessages } from "../../../message";

export const messages = defineMessages("status.remote", {
  "status.remote.setupMacOnly": "Permission setup is available on macOS.",
  "status.remote.setupInstallHost": "Install the remote desktop host component, then check again.",
  "status.remote.setupUpdateRuntime": "Update the remote desktop runtime to check macOS permissions.",
  "status.remote.setupCheckFailed":
    "Sunshine could not complete the permission check. Check the host session, then try again.",
  "status.remote.setupServiceFailed":
    "The remote desktop service could not start. Check that this macOS user has an active GUI session.",
  "status.remote.connectingSunshine": "Connecting through Sunshine…",
  "status.remote.switchingMonitor": "Switching the shared monitor…",
  "status.remote.controlConnected": "Remote control connected.",
  "status.remote.screenLocked": "The screen on {name} is locked",
  "status.remote.macLockScreenOff":
    "{name} is locked. Allow access when locked to see its lock screen and type the password from here.",
  "status.remote.macLockScreenNoScreenRecording":
    "{name} is locked. To control it from here, a person at that Mac must first turn on CodeBot in System Settings > Privacy & Security > Screen & System Audio Recording.",
  "status.remote.macLockScreenNoAccessibility":
    "{name} is locked. To control it from here, a person at that Mac must first turn on CodeBot in System Settings > Privacy & Security > Accessibility.",
  "status.remote.macLockScreenOwnerOnly": "{name} is locked. Only the owner can see and control its lock screen.",
  "status.remote.macLockScreenNoPicture":
    "{name} is locked, and macOS gives no picture of its lock screen. CodeBot tries again.",
  "status.remote.macLockScreenAsleep":
    "{name} is locked and its display does not wake up, so there is no picture of the lock screen. CodeBot tries again.",
  "status.remote.macLockScreenRefused":
    "{name} is locked, and macOS refuses to record its lock screen. CodeBot tries again. Until it works, unlock that Mac at its screen.",
  "status.remote.macLockScreenBlack": "macOS gives only a black picture of the lock screen of {name}.",
  "status.remote.macLockScreenNoKeys":
    "The lock screen of {name} did not react to your key. macOS may not take keys from CodeBot there. Click the password field and try again.",
  "status.remote.windowsSessionDisconnected":
    "The Windows session on {name} is disconnected. Sign in at that PC, or connect its console session again.",
  "status.remote.windowsNoMonitor":
    "{name} has no monitor. Connect a monitor or an HDMI dummy plug to its graphics card, or install a virtual display.",
  "status.remote.windowsAdminPromptOff":
    "Windows asks for permission on {name}. CodeBot cannot show it until you turn on “Allow access when this computer is locked” at that PC: CodeBot > Server Settings > Remote desktop.",
  "status.remote.windowsAdminPromptUpdate":
    "Windows asks for permission on {name}. CodeBot cannot show it until you press Update at that PC: CodeBot > Server Settings > Remote desktop > Update.",
  "status.remote.windowsLockScreenPartOff":
    "Lock screen part on {name} is off: press Update at that PC (CodeBot > Server Settings > Remote desktop).",
  "status.remote.windowsLockScreenOff":
    "{name} shows its lock screen or an admin prompt. To control it from here, go to that PC once: CodeBot > Server Settings > Remote desktop > turn on “Allow access when this computer is locked”.",
  "status.remote.windowsLockScreenUpdate":
    "{name} shows its lock screen or an admin prompt. CodeBot cannot show it until you press Update at that PC: CodeBot > Server Settings > Remote desktop > Update.",
  "status.remote.windowsLockScreenOwnerOnly":
    "{name} shows its lock screen or an admin prompt. Only the owner of this server can control it. The picture comes back after that.",
  "status.remote.windowsLockScreenOtherUser":
    "Another Windows user is signed in at {name}, so CodeBot does not show that screen. Sign in there with your own Windows user.",
  "status.remote.windowsLockScreenNoPicture":
    "Windows gives no picture of the lock screen now. CodeBot tries again every few seconds.",
  "status.remote.windowsLockScreenFailed":
    "The lock screen part on {name} did not answer. CodeBot tries again every few seconds. If this stays, turn the part off and on at that PC.",
  "status.remote.controlFailed": "Remote control failed.",
  "status.remote.stagePreferences": "Loading local chat preferences: {reason}",
  "status.remote.stageConnection": "Connecting to the desktop: {reason}",
  "status.remote.stageCompatibility": "Checking desktop compatibility: {reason}",
  "status.remote.stageAgents": "Loading agents: {reason}",
  "status.remote.stageReads": "Loading read status: {reason}",
  "status.remote.suspendedDetail": "Update CodeBot Mobile or the desktop app before connecting.\n{detail}",
  "status.remote.cooldownDetail":
    "Connection failed after {limit} attempts. Retrying in {minutes}:{seconds}.\n{detail}",
  "status.remote.cooldown": "Connection failed after {limit} attempts. Retrying in {minutes}:{seconds}.",
  "status.remote.connectionLostDetail": {
    one: "Connection lost. Retrying in {count}s.\n{detail}",
    other: "Connection lost. Retrying in {count}s.\n{detail}",
  },
  "status.remote.connectionLost": {
    one: "Connection lost. Retrying in {count}s.",
    other: "Connection lost. Retrying in {count}s.",
  },
  "status.remote.attemptFailedDetail": {
    one: "Connection attempt failed. Retrying in {count}s.\n{detail}",
    other: "Connection attempt failed. Retrying in {count}s.\n{detail}",
  },
  "status.remote.attemptFailed": {
    one: "Connection attempt failed. Retrying in {count}s.",
    other: "Connection attempt failed. Retrying in {count}s.",
  },
  "status.remote.reconnectingDetail": {
    one: "Reconnecting {attempt}/{count}\n{detail}",
    other: "Reconnecting {attempt}/{count}\n{detail}",
  },
  "status.remote.reconnecting": { one: "Reconnecting {attempt}/{count}", other: "Reconnecting {attempt}/{count}" },
  "status.remote.messageCut":
    "[{size} MB of this message is not shown on this device. Open it on the computer that runs the server to read all of it.]",
});
