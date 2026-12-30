import { isAgentTemplateId } from "@codebot/contracts/agent-template-links";
import { parseServerClaim, type ServerClaim } from "@codebot/contracts/hosted-servers";
import {
  type AccountPasswordSignInResult,
  type AccountServiceCheck,
  type AccountServiceSettings,
  type AccountSession,
  AGENT_DEFAULT_KEYS,
  type AgentDefaults,
  type AgentMemoryLimitPreference,
  type AppAppearancePreference,
  type AppBehaviorPreference,
  type AppFontFamily,
  type AppInfo,
  type AppInterfaceSizePreference,
  type AppLanguagePreference,
  type AppLogoColorPreference,
  type ApprovalAutomationPreference,
  type AppSetupState,
  type AppThemePalette,
  type BitwardenConnectorStatus,
  type BusyMessageModePreference,
  type CentralAuthIssue,
  type CentralAuthState,
  type CentralAuthUser,
  type ChatBackgroundColor,
  type ChatWindowTarget,
  type CloudSyncStatus,
  CUSTOM_AGENT_LIMITS,
  type CustomAgentCheckResult,
  type CustomAgentResult,
  type CustomAgentSummary,
  type CustomAgentUsage,
  type CustomProviderResult,
  type CustomProviderSummary,
  DEFAULT_AGENT_DEFAULTS,
  type DetectedAcpAgent,
  type DetectedModelServer,
  type DiscoverModelsResult,
  decodeExternalLinkTarget,
  decodeScheduledUpdateRestart,
  type ExportResult,
  type ExternalLinkBrowser,
  type ExternalLinkBrowsers,
  type ExternalLinkFallback,
  type ExternalLinkPreference,
  type FolderAccessCheck,
  type GitHubConnectorRepositories,
  type GitHubConnectorStatus,
  type HiddenReloadRequest,
  IDLE_RESTART_TARGETS,
  type IdleRestart,
  isAccountPasswordSignInProblem,
  isAgentMemoryLimit,
  isAgentModel,
  isAgentProvider,
  isAgentRowSize,
  isAppAppearance,
  isAppFontFamily,
  isAppInterfaceSize,
  isAppLanguage,
  isAppLogoColor,
  isApprovalAutomationPreference,
  isAppThemePalette,
  isAppThemePaletteId,
  isAutomationRunsPerHour,
  isAvatarColor,
  isBusyMessageMode,
  isChatBackgroundColor,
  isCodexLiveVoice,
  isCustomAgentCheckResult,
  isCustomAgentResult,
  isCustomAgentSummary,
  isCustomAgentUsage,
  isCustomProviderResult,
  isCustomProviderSummary,
  isDetectedAcpAgent,
  isDetectedModelServer,
  isDiscoverModelsResult,
  isElevenLabsSpeechVoice,
  isHiddenReloadRequest,
  isPlanStartAfterMs,
  isProviderDetectionSettings,
  isRemoteDesktopSetupStatus,
  isRemoteDesktopTestStatus,
  isRemoteNetworkRoute,
  isSpeechModelId,
  isSpeechSpeed,
  isSpeechVoice,
  isVoiceLanguage,
  isVoiceModelId,
  isVoiceServerProbe,
  isVoiceServerSettings,
  isVoiceTurnPause,
  isXaiSpeechVoice,
  type LivePageFoldersFile,
  type LivePagePerson,
  type LivePagePreview,
  type LivePageShare,
  type LivePageState,
  type LivePagesList,
  type MobileConnectedDevice,
  type MobileConnectLink,
  type MobileConnectTicket,
  type NotificationOpenedEvent,
  type NotificationPreference,
  type OnePasswordConnectorStatus,
  type ProviderDetectionSettings,
  parseCloudSyncStatus,
  parseGitHubConnectorRepositories,
  parseGitHubConnectorStatus,
  parseLivePageFoldersFile,
  parseLivePagePeople,
  parseLivePagePreview,
  parseLivePageShares,
  parseLivePageState,
  parseLivePagesList,
  parseOnePasswordConnectorStatus,
  QUIT_GUARDS,
  type RemoteDesktopSetupStatus,
  type RemoteDesktopTestStatus,
  type RemoteNetworkRouteState,
  type RemoteSessionReusePreference,
  type SentMessageStats,
  type SpeechAudio,
  type SpeechModelStatus,
  type SpeechSettings,
  UPDATE_PHASES,
  type UpdatePreference,
  type UpdateStatus,
  type VoiceLiveEvent,
  type VoiceLiveSession,
  type VoiceModelStatus,
  type VoiceServerProbe,
  type VoiceServerSettings,
  type VoiceSettings,
  type VoiceSettingsState,
  type VoiceStream,
  type VoiceStreamTranscript,
  type VoiceTranscriptionResult,
  type WorkflowNotificationOpenedEvent,
} from "@codebot/contracts/ipc";
import {
  decodeList,
  decodeRecord,
  emptyDecoder,
  guardedDecoder,
  nullableBoolean,
  nullableNumber,
  nullableString,
  requiredBoolean,
  requiredNumber,
  requiredString,
} from "@codebot/contracts/ipc-decoding";
import {
  isMarketplaceAgentId,
  isMarketplaceSkillSlug,
  type MarketplaceListingLink,
} from "@codebot/contracts/marketplace-links";
import { decodeOwnerTransfer, type OwnerTransfer } from "@codebot/contracts/owner-transfer";
import { isPluginSlug } from "@codebot/contracts/plugin-links";
import {
  type DynamicRecord,
  isBoolean,
  isDynamicRecord,
  isNumber,
  isOneOf,
  isString,
} from "@codebot/contracts/runtime-values";

export function decodeAppInfo(value: unknown): AppInfo {
  const info = decodeRecord(value, "app info");
  const {
    platform,
    variant,
    softwareRendering,
    hourCycle,
    aboveAppsSupport,
    dynamicIslandUnavailable,
    tallWindowButtons,
  } = info;
  if (!isOneOf(["darwin", "win32", "linux"] as const, platform)) throw new Error("Invalid platform.");
  if (!isOneOf(["production", "dev", "preview"] as const, variant)) throw new Error("Invalid variant.");
  if (softwareRendering !== undefined && !isBoolean(softwareRendering))
    throw new Error("Invalid software rendering flag.");
  if (hourCycle !== undefined && !isOneOf(["h12", "h23"] as const, hourCycle)) throw new Error("Invalid hour cycle.");
  if (
    aboveAppsSupport !== undefined &&
    !isOneOf(["restart", "unsupported", "no-compositor"] as const, aboveAppsSupport)
  )
    throw new Error("Invalid agent dock screen support.");
  if (dynamicIslandUnavailable !== undefined && !isBoolean(dynamicIslandUnavailable))
    throw new Error("Invalid Dynamic Island availability.");
  if (tallWindowButtons !== undefined && !isBoolean(tallWindowButtons)) throw new Error("Invalid window button frame.");
  return {
    name: requiredString(info, "name"),
    version: requiredString(info, "version"),
    platform,
    variant,
    ...(softwareRendering === undefined ? {} : { softwareRendering }),
    ...(hourCycle === undefined ? {} : { hourCycle }),
    ...(aboveAppsSupport === undefined ? {} : { aboveAppsSupport }),
    ...(dynamicIslandUnavailable === undefined ? {} : { dynamicIslandUnavailable }),
    ...(tallWindowButtons === undefined ? {} : { tallWindowButtons }),
  };
}

export function decodeSentMessageStats(value: unknown): SentMessageStats {
  const stats = decodeRecord(value, "sent message stats");
  const sentCount = requiredNumber(stats, "sentCount");
  if (!Number.isSafeInteger(sentCount) || sentCount < 0) throw new Error("Invalid sentCount.");
  return { firstSentAt: nullableString(stats, "firstSentAt"), sentCount };
}

export function decodeFolderAccessCheck(value: unknown): FolderAccessCheck {
  const check = decodeRecord(value, "folder access check");
  const blocked = decodeList(check.blocked, "blocked folder", (folder): FolderAccessCheck["blocked"][number] => {
    const pane = requiredString(folder, "pane");
    if (pane !== "mac-full-disk-access" && pane !== "mac-files-and-folders") throw new Error("Invalid pane.");
    return {
      path: requiredString(folder, "path"),
      displayPath: requiredString(folder, "displayPath"),
      cloud: requiredBoolean(folder, "cloud"),
      appData: requiredBoolean(folder, "appData"),
      pane,
    };
  });
  return { blocked };
}

export function decodeAppSetupState(value: unknown): AppSetupState {
  const state = decodeRecord(value, "setup state");
  const { preferredProvider, preferredModel } = state;
  if (preferredProvider !== null && !isAgentProvider(preferredProvider)) throw new Error("Invalid preferredProvider.");
  if (preferredModel !== null && !isAgentModel(preferredModel)) throw new Error("Invalid preferredModel.");
  return { completed: requiredBoolean(state, "completed"), preferredProvider, preferredModel };
}

export const decodeApprovalAutomationPreference: (value: unknown) => ApprovalAutomationPreference = guardedDecoder(
  isApprovalAutomationPreference,
  "approval automation preference",
);

export const decodeHiddenReloadRequest: (value: unknown) => HiddenReloadRequest = guardedDecoder(
  isHiddenReloadRequest,
  "hidden reload request",
);

export function decodeProcessMemory(value: unknown): { private: number } {
  const memory = decodeRecord(value, "process memory");
  if (!isNumber(memory.private)) throw new Error("Invalid process memory.");
  return { private: memory.private };
}

export function decodeBusyMessageModePreference(value: unknown): BusyMessageModePreference {
  const preference = decodeRecord(value, "busy message mode preference");
  if (!isBusyMessageMode(preference.mode)) throw new Error("Invalid busy message mode.");
  return { mode: preference.mode };
}

export function decodeAgentDefaults(value: unknown): AgentDefaults {
  const defaults = decodeRecord(value, "agent defaults");
  const decoded = { ...DEFAULT_AGENT_DEFAULTS };
  for (const key of AGENT_DEFAULT_KEYS) decoded[key] = requiredBoolean(defaults, key);
  if (!isPlanStartAfterMs(defaults.planStartAfterMs)) throw new Error("Invalid plan start time.");
  decoded.planStartAfterMs = defaults.planStartAfterMs;
  if (!isAutomationRunsPerHour(defaults.automationRunsPerHour)) throw new Error("Invalid local script limit.");
  decoded.automationRunsPerHour = defaults.automationRunsPerHour;
  decoded.commitCoAuthor = requiredBoolean(defaults, "commitCoAuthor");
  return decoded;
}

export function decodeAgentMemoryLimitPreference(value: unknown): AgentMemoryLimitPreference {
  const preference = decodeRecord(value, "agent memory limit preference");
  if (!isAgentMemoryLimit(preference.limit)) throw new Error("Invalid agent memory limit.");
  return { limit: preference.limit };
}

export function decodeAppLanguagePreference(value: unknown): AppLanguagePreference {
  const preference = decodeRecord(value, "language preference");
  if (!isAppLanguage(preference.language)) throw new Error("Invalid language.");
  return { language: preference.language };
}

export function decodeAppLogoColorPreference(value: unknown): AppLogoColorPreference {
  const preference = decodeRecord(value, "logo color preference");
  if (!isAppLogoColor(preference.color)) throw new Error("Invalid logo color.");
  return { color: preference.color };
}

function decodeThemePalette(palette: DynamicRecord): AppThemePalette {
  if (!isAppThemePalette(palette)) throw new Error("Invalid theme palette.");
  return { id: palette.id, name: palette.name, scheme: palette.scheme, colors: { ...palette.colors } };
}

function decodeChatBackground(value: unknown): ChatBackgroundColor | null {
  if (value !== null && !isChatBackgroundColor(value)) throw new Error("Invalid chat background.");
  return value;
}

function decodeFontFamily(value: unknown): AppFontFamily | null {
  if (value !== null && !isAppFontFamily(value)) throw new Error("Invalid font.");
  return value;
}

export function decodeInstalledFonts(value: unknown): AppFontFamily[] {
  if (!Array.isArray(value) || !value.every(isAppFontFamily)) throw new Error("Invalid installed fonts.");
  return [...value];
}

export function decodeAppAppearancePreference(value: unknown): AppAppearancePreference {
  const preference = decodeRecord(value, "appearance preference");
  if (!isAppAppearance(preference.appearance)) throw new Error("Invalid appearance.");
  if (typeof preference.transparentWindow !== "boolean") throw new Error("Invalid transparent window.");
  if (preference.palette !== null && !isAppThemePaletteId(preference.palette))
    throw new Error("Invalid theme palette.");
  if (!isAgentRowSize(preference.agentRowSize)) throw new Error("Invalid agent row size.");
  const palettes = decodeList(preference.palettes, "theme palettes", decodeThemePalette);
  return {
    appearance: preference.appearance,
    transparentWindow: preference.transparentWindow,
    palette: preference.palette,
    palettes,
    chatBackgroundLight: decodeChatBackground(preference.chatBackgroundLight),
    chatBackgroundDark: decodeChatBackground(preference.chatBackgroundDark),
    interfaceFont: decodeFontFamily(preference.interfaceFont),
    codeFont: decodeFontFamily(preference.codeFont),
    agentRowSize: preference.agentRowSize,
  };
}

export function decodeAppInterfaceSizePreference(value: unknown): AppInterfaceSizePreference {
  const preference = decodeRecord(value, "interface size preference");
  if (!isAppInterfaceSize(preference.percent)) throw new Error("Invalid interface size.");
  return { percent: preference.percent };
}

export function decodeChatWindowTargets(value: unknown): ChatWindowTarget[] {
  if (!Array.isArray(value)) throw new Error("Invalid chat windows.");
  return value.map((item) => {
    const target = decodeRecord(item, "chat window");
    if (!isString(target.serverId) || !isString(target.agentId)) throw new Error("Invalid chat window.");
    return { serverId: target.serverId, agentId: target.agentId };
  });
}

export function decodeAccountServiceSettings(value: unknown): AccountServiceSettings {
  const settings = decodeRecord(value, "account service settings");
  const url = settings.url;
  if (url !== null && !isString(url)) throw new Error("Invalid account service address.");
  return { url, fixedByEnvironment: requiredBoolean(settings, "fixedByEnvironment") };
}

export function decodeAccountServiceCheck(value: unknown): AccountServiceCheck {
  const check = decodeRecord(value, "account service check");
  const providerName = check.providerName;
  if (!isString(check.url) || (providerName !== null && !isString(providerName))) {
    throw new Error("Invalid account service check.");
  }
  return {
    url: check.url,
    providerName,
    canCreateAccount: check.canCreateAccount === true,
    passwordSignIn: check.passwordSignIn === true,
  };
}

export function decodeAccountPasswordSignInResult(value: unknown): AccountPasswordSignInResult {
  const result = decodeRecord(value, "password sign-in result");
  if (result.ok === true) return { ok: true, state: decodeCentralAuthState(result.state) };
  const problem = isAccountPasswordSignInProblem(result.problem) ? result.problem : "failed";
  const retry = result.retryAfterSeconds;
  return typeof retry === "number" && Number.isFinite(retry) && retry > 0
    ? { ok: false, problem, retryAfterSeconds: retry }
    : { ok: false, problem };
}

export function decodeCentralAuthState(value: unknown): CentralAuthState {
  const state = decodeRecord(value, "account state");
  switch (state.status) {
    case "loading":
    case "signing_in":
      return { status: state.status };
    case "signed_out":
      if (state.reason === undefined) return { status: "signed_out" };
      if (state.reason !== "keyring_changed" && state.reason !== "secret_store_unanswered")
        throw new Error("Invalid signed-out reason.");
      return { status: "signed_out", reason: state.reason };
    case "code_sent": {
      const { developmentCode, issue } = state;
      if (developmentCode !== undefined && !isString(developmentCode)) throw new Error("Invalid developmentCode.");
      return {
        status: "code_sent",
        challengeId: requiredString(state, "challengeId"),
        email: requiredString(state, "email"),
        expiresAt: requiredNumber(state, "expiresAt"),
        resendAvailableAt: requiredNumber(state, "resendAvailableAt"),
        ...(developmentCode === undefined ? {} : { developmentCode }),
        ...(issue === undefined ? {} : { issue: decodeCentralAuthIssue(issue) }),
      };
    }
    case "company_sign_in": {
      const { issue } = state;
      return {
        status: "company_sign_in",
        email: requiredString(state, "email"),
        ...(issue === undefined ? {} : { issue: decodeCentralAuthIssue(issue) }),
      };
    }
    case "browser_sign_in":
      return state.issue === undefined
        ? { status: "browser_sign_in" }
        : { status: "browser_sign_in", issue: decodeCentralAuthIssue(state.issue) };
    case "signed_in":
      return { status: "signed_in", user: decodeCentralAuthUser(state.user) };
    case "error":
      return { status: "error", issue: decodeCentralAuthIssue(state.issue) };
    default:
      throw new Error("Invalid account status.");
  }
}

function decodeCentralAuthUser(value: unknown): CentralAuthUser {
  const user = decodeRecord(value, "account user");
  return {
    id: requiredString(user, "id"),
    email: requiredString(user, "email"),
    name: nullableString(user, "name"),
    avatarUrl: nullableString(user, "avatarUrl"),
    ...optionalAnalyticsEnabled(user),
    ...optionalChatColor(user),
  };
}

function optionalChatColor(user: DynamicRecord): Pick<CentralAuthUser, "chatColor"> {
  const { chatColor } = user;
  if (chatColor === undefined) return {};
  if (chatColor !== null && !isAvatarColor(chatColor)) throw new Error("Invalid chatColor.");
  return { chatColor };
}

function optionalAnalyticsEnabled(user: DynamicRecord): Pick<CentralAuthUser, "analyticsEnabled"> {
  const { analyticsEnabled } = user;
  if (analyticsEnabled === undefined) return {};
  if (analyticsEnabled !== null && !isBoolean(analyticsEnabled)) throw new Error("Invalid analyticsEnabled.");
  return { analyticsEnabled };
}

function decodeCentralAuthIssue(value: unknown): CentralAuthIssue {
  const issue = decodeRecord(value, "account issue");
  const { retryAfterSeconds, reference } = issue;
  if (retryAfterSeconds !== undefined && !isNumber(retryAfterSeconds)) throw new Error("Invalid retryAfterSeconds.");
  if (reference !== undefined && !isString(reference)) throw new Error("Invalid reference.");
  return {
    code: requiredString(issue, "code"),
    message: requiredString(issue, "message"),
    ...(retryAfterSeconds === undefined ? {} : { retryAfterSeconds }),
    ...(reference === undefined ? {} : { reference }),
  };
}

export function decodeMobileConnectTicket(value: unknown): MobileConnectTicket {
  const ticket = decodeRecord(value, "Mobile Connect ticket");
  return { qrData: requiredString(ticket, "qrData"), expiresAt: requiredNumber(ticket, "expiresAt") };
}

export function decodeMobileConnectLink(value: unknown): MobileConnectLink {
  const link = decodeRecord(value, "Mobile Connect link");
  return { url: requiredString(link, "url"), createdAt: requiredNumber(link, "createdAt") };
}

export function decodeOwnerTransferOrNull(value: unknown): OwnerTransfer | null {
  return value === null ? null : decodeOwnerTransfer(value);
}

export function decodeOwnerTransferList(value: unknown): OwnerTransfer[] {
  if (!Array.isArray(value)) throw new Error("Invalid ownership transfers.");
  return value.map(decodeOwnerTransfer);
}

export function decodeMobileConnectedDevices(value: unknown): MobileConnectedDevice[] {
  return decodeList(value, "connected device list", (device) => {
    const { platform } = device;
    if (!isOneOf(["ios", "android", "unknown"] as const, platform)) throw new Error("Invalid platform.");
    return {
      sessionId: requiredString(device, "sessionId"),
      name: requiredString(device, "name"),
      platform,
      connectedAt: requiredNumber(device, "connectedAt"),
      lastActiveAt: requiredNumber(device, "lastActiveAt"),
      via: device.via === "link" ? "link" : "code",
    };
  });
}

export function decodeAccountSessions(value: unknown): AccountSession[] {
  return decodeList(value, "account session list", (session) => {
    const { kind, hostedServer } = session;
    if (!isOneOf(["desktop", "mobile"] as const, kind)) throw new Error("Invalid kind.");
    if (hostedServer !== undefined && !isBoolean(hostedServer)) throw new Error("Invalid hostedServer.");
    return {
      sessionId: requiredString(session, "sessionId"),
      name: requiredString(session, "name"),
      kind,
      current: requiredBoolean(session, "current"),
      connectedAt: requiredNumber(session, "connectedAt"),
      lastActiveAt: requiredNumber(session, "lastActiveAt"),
      ...(hostedServer === undefined ? {} : { hostedServer }),
    };
  });
}

export function decodeUpdateStatus(value: unknown): UpdateStatus {
  const status = decodeRecord(value, "update status");
  const { phase, errorCode, managedByHost, scheduledRestart, idleRestart, stagedVersion, requiredVersion } = status;
  if (!isOneOf(UPDATE_PHASES, phase)) throw new Error("Invalid phase.");
  if (errorCode !== null && !isOneOf(["check_failed", "download_failed", "install_failed"] as const, errorCode)) {
    throw new Error("Invalid errorCode.");
  }
  if (managedByHost !== undefined && !isBoolean(managedByHost)) throw new Error("Invalid managedByHost.");
  if (stagedVersion !== undefined && !isString(stagedVersion)) throw new Error("Invalid stagedVersion.");
  if (requiredVersion !== undefined && !isString(requiredVersion)) throw new Error("Invalid requiredVersion.");
  return {
    phase,
    currentVersion: requiredString(status, "currentVersion"),
    availableVersion: nullableString(status, "availableVersion"),
    progress: nullableNumber(status, "progress"),
    checkedAt: nullableString(status, "checkedAt"),
    message: nullableString(status, "message"),
    errorCode,
    ...(managedByHost === undefined ? {} : { managedByHost }),
    ...(scheduledRestart === undefined ? {} : { scheduledRestart: decodeScheduledUpdateRestart(scheduledRestart) }),
    ...(idleRestart === undefined ? {} : { idleRestart: decodeIdleRestart(idleRestart) }),
    ...(stagedVersion === undefined ? {} : { stagedVersion }),
    ...(requiredVersion === undefined ? {} : { requiredVersion }),
  };
}

function decodeIdleRestart(value: unknown): IdleRestart {
  const restart = decodeRecord(value, "idle restart");
  const { target, waitingFor, error } = restart;
  if (!isOneOf(IDLE_RESTART_TARGETS, target)) throw new Error("Invalid target.");
  if (!Array.isArray(waitingFor) || !waitingFor.every(isString)) throw new Error("Invalid waitingFor.");
  if (error !== undefined && !isString(error)) throw new Error("Invalid error.");
  return { target, waitingFor: [...waitingFor], ...(error === undefined ? {} : { error }) };
}

export function decodeUpdatePreference(value: unknown): UpdatePreference {
  const preference = decodeRecord(value, "update preference");
  return {
    autoDownload: requiredBoolean(preference, "autoDownload"),
    allowRemoteUpdates: requiredBoolean(preference, "allowRemoteUpdates"),
    autoInstall: requiredBoolean(preference, "autoInstall"),
  };
}

export function decodeAppBehaviorPreference(value: unknown): AppBehaviorPreference {
  const preference = decodeRecord(value, "app behavior preference");
  return {
    launchAtLogin: nullableBoolean(preference, "launchAtLogin"),
    keepRunningInBackground: nullableBoolean(preference, "keepRunningInBackground"),
    keepAwake: nullableBoolean(preference, "keepAwake"),
    keepAwakeOnBattery: nullableBoolean(preference, "keepAwakeOnBattery"),
    keepAwakeLidClosed: nullableBoolean(preference, "keepAwakeLidClosed"),
    quitGuard: decodeQuitGuard(preference.quitGuard),
    restartAfterCrash: nullableBoolean(preference, "restartAfterCrash"),
    backgroundEngine: nullableBoolean(preference, "backgroundEngine"),
  };
}

function decodeQuitGuard(value: unknown): AppBehaviorPreference["quitGuard"] {
  if (value === null) return null;
  if (!isOneOf(QUIT_GUARDS, value)) throw new Error("Invalid quitGuard.");
  return value;
}

export function decodeExternalLinkPreference(value: unknown): ExternalLinkPreference {
  const target = decodeExternalLinkTarget(decodeRecord(value, "external link preference").target);
  if (!target) throw new Error("Invalid external link target.");
  return { target };
}

function decodeExternalLinkBrowser(value: unknown): ExternalLinkBrowser {
  const browser = decodeRecord(value, "browser");
  return { name: requiredString(browser, "name"), path: requiredString(browser, "path") };
}

export function decodeExternalLinkBrowserOrNull(value: unknown): ExternalLinkBrowser | null {
  return value === null ? null : decodeExternalLinkBrowser(value);
}

export function decodeExternalLinkBrowsers(value: unknown): ExternalLinkBrowsers {
  const list = decodeRecord(value, "browser list");
  if (!Array.isArray(list.browsers)) throw new Error("Invalid browser list.");
  return {
    defaultBrowser: decodeExternalLinkBrowserOrNull(list.defaultBrowser),
    browsers: list.browsers.map(decodeExternalLinkBrowser),
  };
}

export function decodeExternalLinkFallback(value: unknown): ExternalLinkFallback {
  return { name: requiredString(decodeRecord(value, "external link fallback"), "name") };
}

export function decodeRemoteSessionReusePreference(value: unknown): RemoteSessionReusePreference {
  return {
    keepBetweenRuns: requiredBoolean(decodeRecord(value, "remote session preference"), "keepBetweenRuns"),
  };
}

export function decodeRemoteNetworkRouteState(value: unknown): RemoteNetworkRouteState {
  const state = decodeRecord(value, "remote network route");
  if (!isRemoteNetworkRoute(state.route)) throw new Error("Invalid remote network route.");
  return { route: state.route, tailscaleConnected: requiredBoolean(state, "tailscaleConnected") };
}

export function decodeNotificationPreference(value: unknown): NotificationPreference {
  const preference = decodeRecord(value, "notification preference");
  return {
    desktopNotifications: requiredBoolean(preference, "desktopNotifications"),
    messagePreview: requiredBoolean(preference, "messagePreview"),
    ...(preference.systemPermission === "granted" ||
    preference.systemPermission === "denied" ||
    preference.systemPermission === "not-determined"
      ? { systemPermission: preference.systemPermission }
      : {}),
  };
}

export function decodeNotificationOpenedEvent(value: unknown): NotificationOpenedEvent {
  const opened = decodeRecord(value, "opened notification");
  return {
    serverId: requiredString(opened, "serverId"),
    agentId: requiredString(opened, "agentId"),
    threadId: nullableString(opened, "threadId"),
    ...(opened.channelId === undefined ? {} : { channelId: requiredString(opened, "channelId") }),
    ...(opened.directMemberId === undefined ? {} : { directMemberId: requiredString(opened, "directMemberId") }),
  };
}

export function decodeWorkflowNotificationOpenedEvent(value: unknown): WorkflowNotificationOpenedEvent {
  const opened = decodeRecord(value, "opened workflow notification");
  return { serverId: requiredString(opened, "serverId"), workflowId: requiredString(opened, "workflowId") };
}

const VOICE_MODEL_PHASES: readonly VoiceModelStatus["phase"][] = ["missing", "downloading", "ready", "error"];

export function decodeVoiceModelStatus(value: unknown): VoiceModelStatus {
  const status = decodeRecord(value, "voice model status");
  const { modelId, phase, progress } = status;
  if (!isVoiceModelId(modelId) || !isOneOf(VOICE_MODEL_PHASES, phase) || (progress !== null && !isNumber(progress))) {
    throw new Error("Invalid voice model status.");
  }
  return { modelId, phase, progress, message: nullableString(status, "message") };
}

export function decodeVoiceModelStatuses(value: unknown): VoiceModelStatus[] {
  return decodeList(value, "voice model status list", decodeVoiceModelStatus);
}

export function decodeVoiceSettings(value: unknown): VoiceSettings {
  const { modelId, language } = decodeRecord(value, "voice settings");
  if (!isVoiceModelId(modelId) || !isVoiceLanguage(language)) throw new Error("Invalid voice settings.");
  return { modelId, language };
}

export function decodeVoiceSettingsState(value: unknown): VoiceSettingsState {
  return { ...decodeVoiceSettings(value), saved: requiredBoolean(decodeRecord(value, "voice settings"), "saved") };
}

export function decodeVoiceTranscriptionResult(value: unknown): VoiceTranscriptionResult {
  return { text: requiredString(decodeRecord(value, "voice transcription"), "text") };
}

export function decodeVoiceStream(value: unknown): VoiceStream {
  return { streamId: requiredString(decodeRecord(value, "voice stream"), "streamId") };
}

export function decodeVoiceStreamTranscript(value: unknown): VoiceStreamTranscript {
  const transcript = decodeRecord(value, "voice stream transcript");
  return { streamId: requiredString(transcript, "streamId"), text: requiredString(transcript, "text") };
}

export function decodeSpeechModelStatus(value: unknown): SpeechModelStatus {
  const status = decodeRecord(value, "speech model status");
  const { modelId, phase, progress } = status;
  if (!isSpeechModelId(modelId) || !isOneOf(VOICE_MODEL_PHASES, phase) || (progress !== null && !isNumber(progress))) {
    throw new Error("Invalid speech model status.");
  }
  return { modelId, phase, progress, message: nullableString(status, "message") };
}

export function decodeSpeechSettings(value: unknown): SpeechSettings {
  const settings = decodeRecord(value, "speech settings");
  const { modelId, voice, elevenLabsVoice, xaiVoice, speed, codexLiveVoice, turnPauseMs } = settings;
  if (
    !isSpeechModelId(modelId) ||
    !isSpeechVoice(voice) ||
    !isElevenLabsSpeechVoice(elevenLabsVoice) ||
    !isXaiSpeechVoice(xaiVoice) ||
    !isSpeechSpeed(speed) ||
    !(codexLiveVoice === null || isCodexLiveVoice(codexLiveVoice)) ||
    !isVoiceTurnPause(turnPauseMs)
  )
    throw new Error("Invalid speech settings.");
  return {
    readReplies: requiredBoolean(settings, "readReplies"),
    modelId,
    voice,
    elevenLabsVoice,
    xaiVoice,
    speed,
    codexLive: requiredBoolean(settings, "codexLive"),
    codexLiveVoice,
    turnPauseMs,
  };
}

export function decodeVoiceLiveSession(value: unknown): VoiceLiveSession {
  const session = decodeRecord(value, "live voice session");
  return { sessionId: requiredString(session, "sessionId"), sdp: requiredString(session, "sdp") };
}

export function decodeVoiceLiveEvent(value: unknown): VoiceLiveEvent {
  const event = decodeRecord(value, "live voice event");
  const sessionId = requiredString(event, "sessionId");
  if (event.type === "ended") return { type: "ended", sessionId, error: nullableString(event, "error") };
  const { role } = event;
  if (event.type !== "transcript" || (role !== "user" && role !== "assistant"))
    throw new Error("Invalid live voice event.");
  return {
    type: "transcript",
    sessionId,
    role,
    text: requiredString(event, "text"),
    final: requiredBoolean(event, "final"),
  };
}

export function decodeSpeechAudio(value: unknown): SpeechAudio {
  const audio = decodeRecord(value, "speech audio");
  const { pcm, sampleRate } = audio;
  if (!(pcm instanceof Uint8Array) || pcm.byteLength % 2 !== 0 || !isNumber(sampleRate) || sampleRate <= 0) {
    throw new Error("Invalid speech audio.");
  }
  return { pcm, sampleRate };
}

export function decodeVoiceServerSettings(value: unknown): VoiceServerSettings | null {
  if (value === null) return null;
  if (!isVoiceServerSettings(value)) throw new Error("Invalid voice server settings.");
  const { address, hasApiKey, serverId, routes } = value;
  const { dictation, speech, transcriptionModel, speechModel, voice } = routes;
  return {
    address,
    hasApiKey,
    ...(serverId === undefined ? {} : { serverId }),
    routes: { dictation, speech, transcriptionModel, speechModel, voice },
  };
}

export function decodeVoiceServerProbe(value: unknown): VoiceServerProbe {
  if (!isVoiceServerProbe(value)) throw new Error("Invalid voice server test result.");
  if (!value.ok) return { ok: false, field: value.field, message: value.message };
  const { transcription, speech, voices } = value.models;
  return { ok: true, models: { transcription: [...transcription], speech: [...speech], voices: [...voices] } };
}

export function decodeExportResult(value: unknown): ExportResult {
  return { saved: requiredBoolean(decodeRecord(value, "export result"), "saved") };
}

export function decodePendingListing(value: unknown): string | null {
  return typeof value === "string" && isPluginSlug(value) ? value : null;
}

export function decodePendingAgentTemplate(value: unknown): string | null {
  return typeof value === "string" && isAgentTemplateId(value) ? value : null;
}

export function decodePendingMarketplaceListing(value: unknown): MarketplaceListingLink | null {
  if (!isDynamicRecord(value) || !isString(value.id)) return null;
  if (value.kind === "agent" && isMarketplaceAgentId(value.id)) return { kind: "agent", id: value.id };
  if (value.kind === "skill" && isMarketplaceSkillSlug(value.id)) return { kind: "skill", id: value.id };
  return null;
}

export function decodeAgentImportSkill(value: unknown): string {
  if (!isString(value) || !value) throw new Error("Invalid export skill response.");
  return value;
}

export const decodeVoid = emptyDecoder("IPC returned unexpected data.");

export function decodeCloudSyncStatus(value: unknown): CloudSyncStatus {
  const status = parseCloudSyncStatus(value);
  if (!status) throw new Error("Invalid Cloud Sync response.");
  return status;
}

export function decodeLivePagePreview(value: unknown): LivePagePreview {
  const preview = parseLivePagePreview(value);
  if (!preview) throw new Error("Invalid live page preview.");
  return preview;
}

export function decodeLivePagesList(value: unknown): LivePagesList {
  const list = parseLivePagesList(value);
  if (!list) throw new Error("Invalid live pages response.");
  return list;
}

export function decodeLivePageFoldersFile(value: unknown): LivePageFoldersFile {
  const file = parseLivePageFoldersFile(value);
  if (!file) throw new Error("Invalid Live Pages folders response.");
  return file;
}

export function decodeLivePageState(value: unknown): LivePageState {
  const state = parseLivePageState(value);
  if (!state) throw new Error("Invalid live page response.");
  return state;
}

export function decodeLivePageShares(value: unknown): LivePageShare[] {
  const shares = parseLivePageShares(value);
  if (!shares) throw new Error("Invalid live page shares response.");
  return shares;
}

export function decodeLivePagePeople(value: unknown): LivePagePerson[] {
  const people = parseLivePagePeople(value);
  if (!people) throw new Error("Invalid live page people response.");
  return people;
}

export function decodeGitHubConnectorStatus(value: unknown): GitHubConnectorStatus {
  const status = parseGitHubConnectorStatus(value);
  if (!status) throw new Error("Invalid GitHub connector response.");
  return status;
}

export function decodeGitHubConnectorRepositories(value: unknown): GitHubConnectorRepositories {
  const repositories = parseGitHubConnectorRepositories(value);
  if (!repositories) throw new Error("Invalid GitHub repository list response.");
  return repositories;
}

export function decodeOnePasswordConnectorStatus(value: unknown): OnePasswordConnectorStatus {
  const status = parseOnePasswordConnectorStatus(value);
  if (!status) throw new Error("Invalid 1Password connector response.");
  return status;
}

export function decodeCustomProviders(value: unknown): CustomProviderSummary[] {
  if (!Array.isArray(value) || !value.every(isCustomProviderSummary)) {
    throw new Error("Invalid custom provider list response.");
  }
  return value;
}

export function decodeCustomProviderResult(value: unknown): CustomProviderResult {
  if (!isCustomProviderResult(value)) throw new Error("Invalid custom provider response.");
  return value;
}

export function decodeDetectedModelServers(value: unknown): DetectedModelServer[] {
  if (!Array.isArray(value) || !value.every(isDetectedModelServer)) {
    throw new Error("Invalid model server list response.");
  }
  return value;
}

export function decodeDetectedAcpAgents(value: unknown): DetectedAcpAgent[] {
  if (!Array.isArray(value) || !value.every(isDetectedAcpAgent)) {
    throw new Error("Invalid agent list response.");
  }
  return value;
}

export function decodeCustomAgents(value: unknown): CustomAgentSummary[] {
  if (!Array.isArray(value) || !value.every(isCustomAgentSummary)) {
    throw new Error("Invalid custom agent list response.");
  }
  return value;
}

export function decodeCustomAgentResult(value: unknown): CustomAgentResult {
  if (!isCustomAgentResult(value)) throw new Error("Invalid custom agent response.");
  return value;
}

export function decodeCustomAgentUsage(value: unknown): CustomAgentUsage[] {
  if (!Array.isArray(value) || value.length > CUSTOM_AGENT_LIMITS.agents || !value.every(isCustomAgentUsage)) {
    throw new Error("Invalid custom agent usage response.");
  }
  return value;
}

export function decodeCustomAgentCheckResult(value: unknown): CustomAgentCheckResult {
  if (!isCustomAgentCheckResult(value)) throw new Error("Invalid agent check response.");
  return value;
}

export function decodeDiscoverModelsResult(value: unknown): DiscoverModelsResult {
  if (!isDiscoverModelsResult(value)) throw new Error("Invalid model list response.");
  return value;
}

export function decodeProviderDetectionSettings(value: unknown): ProviderDetectionSettings {
  if (!isProviderDetectionSettings(value)) throw new Error("Invalid detection settings response.");
  return value;
}

export function decodeRemoteDesktopSetupFromMain(value: unknown): RemoteDesktopSetupStatus {
  if (!isRemoteDesktopSetupStatus(value)) throw new Error("Invalid remote desktop setup response.");
  return { ...value };
}
export function decodeRemoteDesktopTestFromMain(value: unknown): RemoteDesktopTestStatus {
  if (!isRemoteDesktopTestStatus(value)) throw new Error("Invalid remote desktop test response.");
  return { ...value };
}

export function decodeBitwardenConnectorStatus(value: unknown): BitwardenConnectorStatus {
  if (
    !value ||
    typeof value !== "object" ||
    !("connected" in value) ||
    !isBoolean(value.connected) ||
    !("connecting" in value) ||
    !isBoolean(value.connecting) ||
    !("serverUrl" in value) ||
    !(value.serverUrl === null || isString(value.serverUrl)) ||
    !("error" in value) ||
    !(value.error === null || isString(value.error))
  )
    throw new Error("Invalid Bitwarden connector response.");
  return { connected: value.connected, connecting: value.connecting, serverUrl: value.serverUrl, error: value.error };
}

export function decodeServerClaim(value: unknown): ServerClaim {
  const claim = parseServerClaim(value);
  if (!claim) throw new Error("Invalid server claim.");
  return claim;
}
