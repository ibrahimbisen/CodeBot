import type { AdvancedFeatureSettings, AppInfo } from "@codebot/contracts/ipc";
import { ADVANCED_FEATURE_IDS } from "@codebot/contracts/ipc";
import type { AppTextKey } from "@codebot/i18n";
import {
  Bell,
  CircleArrowDown,
  Cloud,
  Keyboard,
  MemoryStick,
  Mic,
  MousePointer2,
  Palette,
  PanelRight,
  PanelTop,
  Power,
  Settings,
  Shapes,
  SlidersHorizontal,
  Smartphone,
  SquareTerminal,
  UserRound,
} from "@codebot/ui";
import { SHORTCUT_COMMANDS, SHORTCUT_TITLES } from "@codebot/ui/features/settings/keyboard-shortcuts";
import { ADVANCED_FEATURE_TEXT } from "../advanced/advanced-feature-text";

export type SettingsTab =
  | "general"
  | "appearance"
  | "app-behavior"
  | "notifications"
  | "voice"
  | "keyboard"
  | "dynamic-island"
  | "agent-dock"
  | "computer-use"
  | "profile"
  | "cloud-sync"
  | "mobile-connect"
  | "memory"
  | "updates"
  | "advanced-features"
  | "claude-code"
  | "velm";

type SettingsRow = {
  titleKey: AppTextKey;
  descriptionKey?: AppTextKey;
  macOS?: boolean;
};

export function settingsRowShown(row: { macOS?: boolean }, platform: AppInfo["platform"] | undefined): boolean {
  return row.macOS === undefined || row.macOS === (platform === "darwin");
}

type SettingsNavItem = {
  value: SettingsTab;
  titleKey: AppTextKey;
  descriptionKey: AppTextKey;
  icon: typeof Settings;
  group?: AppTextKey;
  rows: ReadonlyArray<SettingsRow>;
};

export const navItems: ReadonlyArray<SettingsNavItem> = [
  {
    value: "general",
    titleKey: "settings.tab.general.title",
    descriptionKey: "settings.tab.general.description",
    icon: Settings,
    rows: [
      { titleKey: "settings.sendShortcut.title", descriptionKey: "settings.sendShortcut.description" },
      { titleKey: "sidebar.order.title", descriptionKey: "settings.chatOrder.description" },
      { titleKey: "settings.showAgentSteps.title", descriptionKey: "settings.showAgentSteps.description" },
      {
        titleKey: "settings.compactMessageActions.title",
        descriptionKey: "settings.compactMessageActions.description",
      },
      { titleKey: "settings.externalLinks.title", descriptionKey: "settings.externalLinks.description" },
      { titleKey: "settings.browser.agents.title", descriptionKey: "settings.browser.agents.description" },
      { titleKey: "settings.browser.tabLimit.title", descriptionKey: "settings.browser.tabLimit.description" },
    ],
  },
  {
    value: "appearance",
    titleKey: "settings.appearance.title",
    descriptionKey: "settings.tab.appearance.description",
    icon: Palette,
    rows: [
      { titleKey: "sidebar.rowSize.title", descriptionKey: "settings.agentRowSize.description" },
      { titleKey: "settings.appearance.theme.title", descriptionKey: "settings.appearance.theme.description" },
      {
        titleKey: "settings.appearance.transparentWindow.title",
        descriptionKey: "settings.appearance.transparentWindow.description",
        macOS: true,
      },
      { titleKey: "settings.logoColor.title", descriptionKey: "settings.logoColor.description" },
      { titleKey: "settings.chatColor.title", descriptionKey: "settings.chatColor.description" },
      { titleKey: "settings.bubbleStyle.title", descriptionKey: "settings.bubbleStyle.description" },
      { titleKey: "settings.chatBackground.title", descriptionKey: "settings.chatBackground.description" },
      { titleKey: "settings.chatBackdrop.title", descriptionKey: "settings.chatBackdrop.description" },
      { titleKey: "settings.interfaceSize.title", descriptionKey: "settings.interfaceSize.description" },
      { titleKey: "settings.interfaceFont.title", descriptionKey: "settings.interfaceFont.description" },
      { titleKey: "settings.codeFont.title", descriptionKey: "settings.codeFont.description" },
      { titleKey: "settings.backgroundBlur.title", descriptionKey: "settings.backgroundBlur.description" },
      { titleKey: "settings.movingFaces.title", descriptionKey: "settings.movingFaces.description" },
      { titleKey: "settings.startupAnimation.title", descriptionKey: "settings.startupAnimation.description" },
    ],
  },
  {
    value: "notifications",
    titleKey: "settings.tab.notifications.title",
    descriptionKey: "settings.tab.notifications.description",
    icon: Bell,
    rows: [
      { titleKey: "settings.notifications.whatYouHear" },
      { titleKey: "settings.desktopNotifications.title", descriptionKey: "settings.desktopNotifications.description" },
      { titleKey: "settings.notificationPreview.title", descriptionKey: "settings.notificationPreview.description" },
      { titleKey: "settings.testNotification.title", descriptionKey: "settings.testNotification.description" },
      { titleKey: "settings.taskSound.title", descriptionKey: "settings.taskSound.description" },
      { titleKey: "settings.soundFeedback.title", descriptionKey: "settings.soundFeedback.description" },
    ],
  },
  {
    value: "voice",
    titleKey: "settings.tab.voice.title",
    descriptionKey: "settings.tab.voice.description",
    icon: Mic,
    rows: [
      { titleKey: "settings.voice.dictation.section" },
      { titleKey: "settings.voice.language.section", descriptionKey: "settings.voice.language.description" },
      { titleKey: "settings.voice.pause.title", descriptionKey: "settings.voice.pause.description" },
      {
        titleKey: "settings.voice.speech.readReplies.title",
        descriptionKey: "settings.voice.speech.readReplies.description",
      },
      { titleKey: "settings.voice.speech.voice.title" },
      { titleKey: "settings.voice.speech.speed.title" },
      { titleKey: "settings.voice.talkKey.title", descriptionKey: "settings.voice.talkKey.description" },
      {
        titleKey: "settings.voice.speech.codexLive.title",
        descriptionKey: "settings.voice.speech.codexLive.description",
      },
    ],
  },
  {
    value: "keyboard",
    titleKey: "settings.tab.keyboard.title",
    descriptionKey: "settings.tab.keyboard.description",
    icon: Keyboard,
    rows: SHORTCUT_COMMANDS.map((command) => ({ titleKey: SHORTCUT_TITLES[command] })),
  },
  {
    value: "claude-code",
    titleKey: "claudeCode.tab.title",
    descriptionKey: "claudeCode.tab.description",
    icon: SquareTerminal,
    rows: [
      { titleKey: "claudeCode.section.hooks" },
      { titleKey: "claudeCode.section.plugins" },
      { titleKey: "claudeCode.section.agents" },
      { titleKey: "claudeCode.section.outputStyles" },
    ],
  },
  {
    value: "velm",
    titleKey: "velm.title",
    descriptionKey: "velm.settings.description",
    icon: Shapes,
    rows: [{ titleKey: "velm.settings.importMiro.title", descriptionKey: "velm.settings.importMiro.description" }],
  },
  {
    value: "profile",
    titleKey: "settings.tab.profile.title",
    descriptionKey: "settings.tab.profile.description",
    icon: UserRound,
    group: "settings.sections.group.account",
    rows: [
      { titleKey: "settings.profile.email.title", descriptionKey: "settings.profile.email.description" },
      { titleKey: "settings.profile.sessions.title", descriptionKey: "settings.profile.sessions.description" },
    ],
  },
  {
    value: "cloud-sync",
    titleKey: "cloudSync.title",
    descriptionKey: "cloudSync.description",
    icon: Cloud,
    group: "settings.sections.group.account",
    rows: [
      { titleKey: "cloudSync.address.title", descriptionKey: "cloudSync.address.description" },
      { titleKey: "cloudSync.account.title", descriptionKey: "cloudSync.account.description" },
    ],
  },
  {
    value: "mobile-connect",
    titleKey: "settings.tab.mobileConnect.title",
    descriptionKey: "settings.tab.mobileConnect.description",
    icon: Smartphone,
    group: "settings.sections.group.account",
    rows: [
      {
        titleKey: "settings.mobileConnect.phones.title",
        descriptionKey: "settings.mobileConnect.phones.description",
      },
      { titleKey: "settings.mobileConnect.phones.add", descriptionKey: "settings.mobileConnect.add.question" },
      { titleKey: "settings.mobileConnect.link.title", descriptionKey: "settings.mobileConnect.link.cardHint" },
      {
        titleKey: "settings.mobileConnect.route.title",
        descriptionKey: "settings.mobileConnect.route.description",
      },
    ],
  },
  {
    value: "app-behavior",
    titleKey: "settings.appBehavior.title",
    descriptionKey: "settings.tab.appBehavior.description",
    icon: Power,
    group: "settings.sections.group.thisComputer",
    rows: [
      { titleKey: "settings.launchAtLogin.title", descriptionKey: "settings.launchAtLogin.description" },
      { titleKey: "settings.restoreWorkspace.title", descriptionKey: "settings.restoreWorkspace.description" },
      { titleKey: "settings.keepRemoteSessions.title", descriptionKey: "settings.keepRemoteSessions.description" },
      { titleKey: "settings.quitGuard.title", descriptionKey: "settings.quitGuard.description", macOS: true },
      {
        titleKey: "settings.restartAfterCrash.title",
        descriptionKey: "settings.restartAfterCrash.description",
        macOS: true,
      },
      { titleKey: "settings.keepRunning.title", descriptionKey: "settings.keepRunning.description", macOS: false },
      {
        titleKey: "settings.backgroundEngine.title",
        descriptionKey: "settings.backgroundEngine.description",
        macOS: true,
      },
      { titleKey: "settings.menuBar.title", descriptionKey: "settings.menuBar.description", macOS: true },
      { titleKey: "settings.keepAwake.title", descriptionKey: "settings.keepAwake.description" },
      { titleKey: "settings.keepAwakeOnBattery.title", descriptionKey: "settings.keepAwakeOnBattery.description" },
      {
        titleKey: "settings.keepAwakeLidClosed.title",
        descriptionKey: "settings.keepAwakeLidClosed.description",
        macOS: true,
      },
      { titleKey: "settings.allAccountsUsage.title", descriptionKey: "settings.allAccountsUsage.description" },
      { titleKey: "settings.computerUsage.title", descriptionKey: "settings.computerUsage.description" },
    ],
  },
  {
    value: "dynamic-island",
    titleKey: "settings.tab.dynamicIsland.title",
    descriptionKey: "settings.tab.dynamicIsland.description",
    icon: PanelTop,
    group: "settings.sections.group.thisComputer",
    rows: [
      { titleKey: "settings.notch.show.title", descriptionKey: "settings.notch.show.description", macOS: true },
      {
        titleKey: "settings.notch.show.titleTopOfScreen",
        descriptionKey: "settings.notch.show.description",
        macOS: false,
      },
      { titleKey: "settings.notch.idle.title", descriptionKey: "settings.notch.idle.description" },
      { titleKey: "settings.notch.displays.title", descriptionKey: "settings.notch.displays.description" },
      { titleKey: "settings.notch.haptics.title", descriptionKey: "settings.notch.haptics.description", macOS: true },
      { titleKey: "settings.notch.servers.title", descriptionKey: "settings.notch.servers.description" },
      { titleKey: "settings.notch.size.title", descriptionKey: "settings.notch.size.description" },
    ],
  },
  {
    value: "agent-dock",
    titleKey: "settings.tab.agentDock.title",
    descriptionKey: "settings.tab.agentDock.description",
    icon: PanelRight,
    group: "settings.sections.group.thisComputer",
    rows: [
      { titleKey: "settings.agentDock.show.title", descriptionKey: "settings.agentDock.show.description" },
      { titleKey: "settings.agentDock.placement.title", descriptionKey: "settings.agentDock.placement.description" },
      { titleKey: "settings.agentDock.display.title", descriptionKey: "settings.agentDock.display.description" },
      { titleKey: "settings.agentDock.size.title", descriptionKey: "settings.agentDock.size.description" },
      { titleKey: "settings.agentDock.agents.title" },
    ],
  },
  {
    value: "computer-use",
    titleKey: "settings.tab.computerUse.title",
    descriptionKey: "settings.tab.computerUse.description",
    icon: MousePointer2,
    group: "settings.sections.group.thisComputer",
    rows: [{ titleKey: "computerUse.permissions.title", descriptionKey: "computerUse.permissions.description" }],
  },
  {
    value: "memory",
    titleKey: "memoryUsage.title",
    descriptionKey: "memoryUsage.description",
    icon: MemoryStick,
    group: "settings.sections.group.thisComputer",
    rows: [
      { titleKey: "memoryUsage.parts.title", descriptionKey: "memoryUsage.parts.leakRule" },
      { titleKey: "memoryUsage.history.title", descriptionKey: "memoryUsage.history.description" },
    ],
  },
  {
    value: "updates",
    titleKey: "settings.tab.updates.title",
    descriptionKey: "settings.tab.updates.description",
    icon: CircleArrowDown,
    group: "settings.sections.group.thisComputer",
    rows: [
      { titleKey: "appUpdate.server.title", descriptionKey: "appUpdate.server.description" },
      { titleKey: "settings.updates.idleRestart.title" },
      { titleKey: "settings.updates.autoDownload.title", descriptionKey: "settings.updates.autoDownload.description" },
      { titleKey: "appUpdate.autoRestart.title", descriptionKey: "appUpdate.autoRestart.description" },
      { titleKey: "settings.updates.allowRemote.title", descriptionKey: "settings.updates.allowRemote.description" },
      { titleKey: "settings.updates.managed.title", descriptionKey: "settings.updates.managed.description" },
    ],
  },
  {
    value: "advanced-features",
    titleKey: "advanced.tab.title",
    descriptionKey: "advanced.tab.description",
    icon: SlidersHorizontal,
    rows: [
      { titleKey: "advanced.browser.title" },
      ...ADVANCED_FEATURE_IDS.map((id) => ({ titleKey: ADVANCED_FEATURE_TEXT[id].title })),
    ],
  },
];

export function navItem(tab: SettingsTab): SettingsNavItem {
  const found = navItems.find((item) => item.value === tab);
  if (!found) throw new Error(`Unknown settings tab: ${tab}`);
  return found;
}

export function settingsTabShown(
  tab: SettingsTab,
  window: {
    platform: AppInfo["platform"] | undefined;
    chatWindow: boolean;
    advanced: AdvancedFeatureSettings | undefined;
    velm?: boolean;
  },
): boolean {
  if (tab === "velm") return window.velm === true;
  if (tab === "memory") return window.platform !== undefined && !window.chatWindow;
  if (tab === "claude-code") return !window.chatWindow;
  // The Computer Use driver ships for macOS only: on Windows and Linux the tab could only say "driver missing".
  if (tab === "computer-use") return window.advanced?.computerUse === true && window.platform === "darwin";
  if (tab === "dynamic-island") return dynamicIslandSettingsShown(window.platform, window.chatWindow);
  if (tab === "agent-dock") return window.platform !== undefined && !window.chatWindow;
  return true;
}

export function dynamicIslandSettingsShown(platform: AppInfo["platform"] | undefined, chatWindow: boolean): boolean {
  return platform !== undefined && !chatWindow;
}
