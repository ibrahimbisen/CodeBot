import type {
  AccountSession,
  AppInfo,
  AvatarColor,
  AvatarImageInput,
  CentralAuthUser,
  DynamicIslandGeometry,
  MobileConnectedDevice,
  MobileConnectLink,
  MobileConnectTicket,
  RemoteNetworkRoute,
  RemoteNetworkRouteState,
  ServerNotificationLevel,
  ServerSummary,
  UpdateStatus,
} from "@codebot/contracts/ipc";
import {
  Alert,
  AlertActions,
  AlertContent,
  AlertDescription,
  AlertIcon,
  Button,
  Tabs,
  TriangleAlert,
} from "@codebot/ui";
import type { AccountServiceModel } from "@codebot/ui/features/settings/AccountServiceCard";
import type { GeneralSettingsValue } from "@codebot/ui/features/settings/app-settings";
import {
  SettingsDialogShell,
  SettingsNavGroupLabel,
  type SettingsPagePlacement,
} from "@codebot/ui/features/settings/SettingsDialogShell";
import type { MobileInstallRequest } from "@codebot/ui/features/settings/SettingsMobileConnectTab";
import { SettingsMobileConnectTab } from "@codebot/ui/features/settings/SettingsMobileConnectTab";
import { SettingsProfileTab } from "@codebot/ui/features/settings/SettingsProfileTab";
import { SettingsUpdatesTab } from "@codebot/ui/features/settings/SettingsUpdatesTab";
import { createSettingsMobileConnectStore } from "@codebot/ui/features/settings/stores/mobile-connect-store";
import { createSettingsProfileStore } from "@codebot/ui/features/settings/stores/profile-store";
import { createSettingsUpdatesStore } from "@codebot/ui/features/settings/stores/updates-store";
import { createEffect, createSignal, Loading, lazy, Show, untrack } from "solid-js";
import { useI18n } from "../../i18n-context";
import { usePlatform } from "../../platform";
import { useAdvancedFeatures } from "../advanced/advanced-features-context";
import { SettingsClaudeCodeTab } from "../claude-code/SettingsClaudeCodeTab";
import { ComputerUseSetup } from "../computer-use/ComputerUseSetup";
import type { CodexLiveAccess } from "../speech/codex-live-access";
import { UpdateServerSetting } from "../updates/UpdateServerSetting";
import { SettingsVelmTab } from "../velm/SettingsVelmTab";
import { useVelmActions, velmAvailableOn } from "../velm/velm-actions";
import { BlockedPeople } from "./BlockedPeople";
import type { LiveVoiceAccountChoice } from "./LiveVoiceAccountRow";
import { createNotificationLevelsStore } from "./notification-levels-store";
import { PeopleAccess } from "./PeopleAccess";
import { createPeopleAccessStore } from "./people-access-store";
import { createProfileActivityStore } from "./profile-activity-store";
import { renderProfileShareImage } from "./profile-share-image";
import { SettingsAdvancedFeaturesTab } from "./SettingsAdvancedFeaturesTab";
import { type AgentDockSettingsModel, SettingsAgentDockTab } from "./SettingsAgentDockTab";
import { SettingsCloudSyncTab } from "./SettingsCloudSyncTab";
import { SettingsDynamicIslandTab } from "./SettingsDynamicIslandTab";
import { SettingsGeneralTab } from "./SettingsGeneralTab";
import { SettingsKeyboardTab } from "./SettingsKeyboardTab";
import { SettingsNotificationsTab } from "./SettingsNotificationsTab";
import { SettingsVoiceTab } from "./SettingsVoiceTab";
import { dynamicIslandSettingsShown, navItem, navItems, type SettingsTab, settingsTabShown } from "./settings-tabs";
import { createSettingsVoiceStore } from "./settings-voice-store";

const SettingsMemoryTab = lazy(() =>
  import("./SettingsMemoryTab").then((module) => ({ default: module.SettingsMemoryTab })),
);

const BATTERY_HINT_KEY = "codebot.batteryHintDismissed";

function readBatteryHintDismissed(): boolean {
  try {
    return localStorage.getItem(BATTERY_HINT_KEY) === "1";
  } catch {
    return false;
  }
}

export interface SettingsModalProps {
  open: boolean;
  value: GeneralSettingsValue;
  onValueChange: (value: GeneralSettingsValue) => void;
  preferencesLoadFailed?: boolean;
  onRetryPreferencesLoad?: () => void;
  appInfo: AppInfo | null;
  chatWindow?: boolean;
  builtInDisplayGeometry?: DynamicIslandGeometry | undefined;
  agentDock?: AgentDockSettingsModel | undefined;
  servers?: readonly ServerSummary[];
  onSetServerNotificationLevel?: ((serverId: string, level: ServerNotificationLevel) => Promise<void>) | undefined;
  onSetServerMuted?: ((serverId: string, muted: boolean, durationMs?: number) => Promise<void>) | undefined;
  notificationFocusRequest?: { serverId: string; nonce: number } | null | undefined;
  updateStatus: UpdateStatus;
  onUpdateAction: () => Promise<void>;
  onOpenWhatsNew?: (() => void) | undefined;
  onCancelScheduledRestart?: () => Promise<void>;
  onRestartWhenIdle?: () => Promise<void>;
  onCancelIdleRestart?: () => Promise<void>;
  onRestartNow?: () => Promise<void>;
  account: CentralAuthUser;
  onUpdateAccountName: (name: string) => Promise<void>;
  onUpdateAccountAvatar: (image: AvatarImageInput | null) => Promise<void>;
  onSetChatColor: (color: AvatarColor | null) => Promise<void>;
  onCreateMobileConnect?: () => Promise<MobileConnectTicket>;
  onCancelMobileConnect?: () => Promise<void>;
  onGetMobileConnectLink?: () => Promise<MobileConnectLink | null>;
  onCreateMobileConnectLink?: () => Promise<MobileConnectLink>;
  onRevokeMobileConnectLink?: () => Promise<void>;
  onListMobileConnectedDevices?: () => Promise<MobileConnectedDevice[]>;
  onRevokeMobileConnectedDevice?: (sessionId: string) => Promise<void>;
  onGetRemoteNetworkRoute?: () => Promise<RemoteNetworkRouteState>;
  onSetRemoteNetworkRoute?: (route: RemoteNetworkRoute) => Promise<RemoteNetworkRouteState>;
  onListAccountSessions?: () => Promise<AccountSession[]>;
  onRevokeAccountSession?: (sessionId: string) => Promise<void>;
  accountService?: AccountServiceModel | undefined;
  onSignOut?: (() => Promise<void>) | undefined;
  processAvatarFile?: (file: File) => Promise<AvatarImageInput>;
  codexLiveAccess?: CodexLiveAccess | undefined;
  liveVoiceAccount?: LiveVoiceAccountChoice | undefined;
  onConnectCodex?: (() => void) | undefined;
  mobileInstallRequest?: MobileInstallRequest | null;
  onMobileInstallRequestHandled?: (() => void) | undefined;
  onTestNotification?: () => void | Promise<void>;
  onOpenNotificationSettings?: () => void | Promise<void>;
  notificationsBlocked?: boolean | undefined;
  onRefreshNotificationPermission?: (() => void | Promise<void>) | undefined;
  restoreFocusTarget?: HTMLElement | null;
  initialTab?: SettingsTab | undefined;
  openTab?: SettingsTab | undefined;
  onTabShown?: ((tab: SettingsTab | undefined) => void) | undefined;
  page: SettingsPagePlacement | undefined;
}

export function SettingsModal(props: SettingsModalProps) {
  const i18n = useI18n();
  const advancedFeatures = useAdvancedFeatures();
  const [activeTab, setActiveTab] = createSignal<SettingsTab>(untrack(() => props.initialTab) ?? "general");
  let modalElement: HTMLElement | undefined;
  const peopleAccess = createPeopleAccessStore(() => props.open);
  const profile = createSettingsProfileStore(props, () => activeTab() === "profile");
  const profileActivity = createProfileActivityStore(
    () => props.open && activeTab() === "profile",
    (stats) => renderProfileShareImage(props.account, stats),
  );
  const mobileConnect = createSettingsMobileConnectStore(props, () => activeTab() === "mobile-connect");
  const updates = createSettingsUpdatesStore(props);
  const voice = createSettingsVoiceStore(() => props.open && activeTab() === "voice");
  const notificationLevels = createNotificationLevelsStore({
    visible: () => props.open && activeTab() === "notifications",
    servers: () => props.servers ?? [],
  });
  const dynamicIslandShown = () => dynamicIslandSettingsShown(props.appInfo?.platform, props.chatWindow === true);
  const platform = usePlatform();
  const velmActions = useVelmActions();
  const velmShown = () => props.chatWindow !== true && velmAvailableOn(platform);
  createEffect(
    () => (props.open ? props.openTab : undefined),
    (tab) => {
      if (!tab) return;
      setActiveTab(tab);
    },
  );
  createEffect(
    () => ({ tab: props.open ? activeTab() : undefined, notify: props.onTabShown }),
    ({ tab, notify }) => {
      notify?.(tab);
    },
  );
  const agentDockShown = () =>
    settingsTabShown("agent-dock", {
      platform: props.appInfo?.platform,
      chatWindow: props.chatWindow === true,
      advanced: advancedFeatures.settings(),
    }) && props.agentDock !== undefined;
  const memoryShown = () =>
    settingsTabShown("memory", {
      platform: props.appInfo?.platform,
      chatWindow: props.chatWindow === true,
      advanced: advancedFeatures.settings(),
    });
  const visibleNavItems = () =>
    navItems.filter(
      (item) =>
        settingsTabShown(item.value, {
          platform: props.appInfo?.platform,
          chatWindow: props.chatWindow === true,
          advanced: advancedFeatures.settings(),
          velm: velmShown(),
        }) &&
        (item.value !== "agent-dock" || props.agentDock !== undefined),
    );

  const title = () => i18n.t(navItem(activeTab()).titleKey);
  const description = () => i18n.t(navItem(activeTab()).descriptionKey);

  const tabsProps = {
    get value() {
      return activeTab();
    },
    onChange(value: string) {
      if (
        value === "general" ||
        value === "appearance" ||
        value === "app-behavior" ||
        value === "notifications" ||
        value === "voice" ||
        value === "keyboard" ||
        (value === "dynamic-island" && dynamicIslandShown()) ||
        (value === "agent-dock" && agentDockShown()) ||
        (value === "computer-use" && advancedFeatures.enabled("computerUse")) ||
        value === "advanced-features" ||
        (value === "claude-code" && props.chatWindow !== true) ||
        (value === "memory" && memoryShown()) ||
        (value === "velm" && velmShown()) ||
        value === "profile" ||
        value === "cloud-sync" ||
        value === "mobile-connect" ||
        value === "updates"
      ) {
        setActiveTab(value);
      }
    },
    orientation: "vertical" as const,
    activationMode: "automatic" as const,
  };

  const preferencesLoadError = () => (
    <Show when={props.preferencesLoadFailed}>
      <Alert tone="danger" role="alert" report={{ operation: "settings", source: "system", cause_code: "unknown" }}>
        <AlertIcon>
          <TriangleAlert aria-hidden="true" />
        </AlertIcon>
        <AlertContent>
          <AlertDescription>{i18n.t("settings.preferences.loadFailed")}</AlertDescription>
        </AlertContent>
        <Show when={props.onRetryPreferencesLoad}>
          {(retry) => (
            <AlertActions>
              <Button type="button" variant="outline" size="sm" onClick={() => retry()()}>
                {i18n.t("common.retry")}
              </Button>
            </AlertActions>
          )}
        </Show>
      </Alert>
    </Show>
  );

  function updateSetting<Key extends keyof GeneralSettingsValue>(key: Key, value: GeneralSettingsValue[Key]): void {
    props.onValueChange({ ...props.value, [key]: value });
  }

  function updateSettings(patch: Partial<GeneralSettingsValue>): void {
    props.onValueChange({ ...props.value, ...patch });
  }

  // The offer to stay awake on battery shows once on the phone page; "Not now" and "Keep awake on battery" end it.
  const [batteryHintDismissed, setBatteryHintDismissed] = createSignal(readBatteryHintDismissed());
  const batteryHint = () =>
    props.value.keepAwakeOnBattery === false && !batteryHintDismissed()
      ? {
          onTurnOn: () => {
            updateSettings({ keepAwake: true, keepAwakeOnBattery: true });
            dismissBatteryHint();
          },
          onDismiss: dismissBatteryHint,
        }
      : undefined;
  function dismissBatteryHint(): void {
    setBatteryHintDismissed(true);
    try {
      localStorage.setItem(BATTERY_HINT_KEY, "1");
    } catch {
      // Storage is not available: the offer shows again at the next start.
    }
  }

  return (
    <Tabs.Root {...tabsProps} class="settings-modal-tabs-root">
      <SettingsDialogShell
        class="app-settings-modal-shell"
        page={props.page}
        open={props.open}
        title={title()}
        description={description()}
        contentKey={activeTab()}
        restoreFocusTarget={props.restoreFocusTarget}
        onContentElement={(element) => (modalElement = element)}
        sidebar={
          <Tabs.List class="settings-modal-nav" aria-label={i18n.t("settings.sections.label")}>
            {visibleNavItems().map((item, index, items) => {
              const NavIcon = item.icon;
              const group = item.group !== items[index - 1]?.group ? item.group : undefined;
              return (
                <>
                  {group ? <SettingsNavGroupLabel label={i18n.t(group)} /> : null}
                  <Tabs.Trigger
                    class="settings-modal-nav-item"
                    value={item.value}
                    aria-current={activeTab() === item.value ? "page" : undefined}
                  >
                    <NavIcon aria-hidden="true" />
                    <span>{i18n.t(item.titleKey)}</span>
                    <Show when={item.value === "profile" && peopleAccess.waiting() > 0}>
                      <span
                        class="settings-modal-nav-count"
                        role="img"
                        aria-label={i18n.t("chat-invitations.access.waitingBadge", { count: peopleAccess.waiting() })}
                      >
                        {peopleAccess.waiting()}
                      </span>
                    </Show>
                  </Tabs.Trigger>
                </>
              );
            })}
          </Tabs.List>
        }
      >
        <Tabs.Content value="general" class="settings-modal-tab-panel" data-tab="general">
          {preferencesLoadError()}
          <SettingsGeneralTab
            part="general"
            value={props.value}
            variant={props.appInfo?.variant ?? "production"}
            platform={props.appInfo?.platform}
            onUpdateSetting={updateSetting}
            onUpdateSettings={updateSettings}
            selectMount={modalElement}
            chatColor={props.account.chatColor ?? null}
            onSetChatColor={props.onSetChatColor}
          />
        </Tabs.Content>

        <Tabs.Content value="appearance" class="settings-modal-tab-panel" data-tab="appearance">
          {preferencesLoadError()}
          <SettingsGeneralTab
            part="appearance"
            value={props.value}
            variant={props.appInfo?.variant ?? "production"}
            platform={props.appInfo?.platform}
            onUpdateSetting={updateSetting}
            onUpdateSettings={updateSettings}
            selectMount={modalElement}
            chatColor={props.account.chatColor ?? null}
            onSetChatColor={props.onSetChatColor}
          />
        </Tabs.Content>

        <Tabs.Content value="app-behavior" class="settings-modal-tab-panel" data-tab="app-behavior">
          {preferencesLoadError()}
          <SettingsGeneralTab
            part="app-behavior"
            value={props.value}
            variant={props.appInfo?.variant ?? "production"}
            platform={props.appInfo?.platform}
            onUpdateSetting={updateSetting}
            onUpdateSettings={updateSettings}
            selectMount={modalElement}
            chatColor={props.account.chatColor ?? null}
            onSetChatColor={props.onSetChatColor}
          />
        </Tabs.Content>

        <Tabs.Content value="notifications" class="settings-modal-tab-panel" data-tab="notifications">
          {preferencesLoadError()}
          <SettingsNotificationsTab
            value={props.value}
            onUpdateSetting={updateSetting}
            onUpdateSettings={updateSettings}
            onTestNotification={props.onTestNotification}
            notificationsBlocked={props.notificationsBlocked}
            onRefreshNotificationPermission={props.onRefreshNotificationPermission}
            onOpenNotificationSettings={
              props.appInfo?.platform === "darwin" || props.appInfo?.platform === "win32"
                ? props.onOpenNotificationSettings
                : undefined
            }
            levels={notificationLevels}
            onSetServerLevel={(serverId, level) =>
              props.onSetServerNotificationLevel?.(serverId, level) ?? Promise.resolve()
            }
            onSetServerMuted={(serverId, muted, durationMs) =>
              props.onSetServerMuted?.(serverId, muted, durationMs) ?? Promise.resolve()
            }
            focusRequest={props.notificationFocusRequest}
            menuMount={modalElement}
          />
        </Tabs.Content>

        <Tabs.Content value="voice" class="settings-modal-tab-panel" data-tab="voice">
          <SettingsVoiceTab
            store={voice}
            selectMount={modalElement}
            codexLiveAccess={props.codexLiveAccess}
            onConnectCodex={props.onConnectCodex}
            liveVoiceAccount={props.liveVoiceAccount}
            platform={props.appInfo?.platform}
            servers={props.servers}
          />
        </Tabs.Content>

        <Tabs.Content value="keyboard" class="settings-modal-tab-panel" data-tab="keyboard">
          <SettingsKeyboardTab />
        </Tabs.Content>

        <Show when={dynamicIslandShown()}>
          <Tabs.Content value="dynamic-island" class="settings-modal-tab-panel" data-tab="dynamic-island">
            {preferencesLoadError()}
            <SettingsDynamicIslandTab
              value={props.value}
              variant={props.appInfo?.variant ?? "production"}
              platform={props.appInfo?.platform}
              builtInDisplayGeometry={props.builtInDisplayGeometry}
              servers={props.servers ?? []}
              onUpdateSetting={updateSetting}
              onUpdateSettings={updateSettings}
            />
          </Tabs.Content>
        </Show>

        <Show when={agentDockShown() && props.agentDock}>
          {(model) => (
            <Tabs.Content value="agent-dock" class="settings-modal-tab-panel" data-tab="agent-dock">
              <SettingsAgentDockTab model={model()} selectMount={modalElement} />
            </Tabs.Content>
          )}
        </Show>

        <Show when={advancedFeatures.enabled("computerUse")}>
          <Tabs.Content value="computer-use" class="settings-modal-tab-panel" data-tab="computer-use">
            <ComputerUseSetup variant="settings" />
          </Tabs.Content>
        </Show>

        <Show when={velmShown()}>
          <Tabs.Content value="velm" class="settings-modal-tab-panel" data-tab="velm">
            <SettingsVelmTab onOpenVelm={velmActions.open} />
          </Tabs.Content>
        </Show>

        <Show when={props.chatWindow !== true}>
          <Tabs.Content value="claude-code" class="settings-modal-tab-panel" data-tab="claude-code">
            <Show when={activeTab() === "claude-code"}>
              <SettingsClaudeCodeTab />
            </Show>
          </Tabs.Content>
        </Show>

        <Tabs.Content value="advanced-features" class="settings-modal-tab-panel" data-tab="advanced-features">
          <SettingsAdvancedFeaturesTab />
        </Tabs.Content>

        <Tabs.Content value="profile" class="settings-modal-tab-panel profile-panel" data-tab="profile">
          <SettingsProfileTab
            store={profile}
            account={props.account}
            activity={profileActivity}
            canListSessions={Boolean(props.onListAccountSessions)}
            canRevokeSession={Boolean(props.onRevokeAccountSession)}
            onSignOut={props.onSignOut}
            service={props.accountService}
            peopleAccess={<PeopleAccess store={peopleAccess} />}
            blockedPeople={<BlockedPeople />}
          />
        </Tabs.Content>

        <Tabs.Content value="cloud-sync" class="settings-modal-tab-panel" data-tab="cloud-sync">
          <SettingsCloudSyncTab />
        </Tabs.Content>

        <Tabs.Content value="mobile-connect" class="settings-modal-tab-panel" data-tab="mobile-connect">
          <SettingsMobileConnectTab
            store={mobileConnect}
            canCreateTicket={Boolean(props.onCreateMobileConnect)}
            canCancelTicket={Boolean(props.onCancelMobileConnect)}
            canManageLink={Boolean(props.onCreateMobileConnectLink && props.onRevokeMobileConnectLink)}
            canRevokeDevice={Boolean(props.onRevokeMobileConnectedDevice)}
            canSetRoute={Boolean(props.onSetRemoteNetworkRoute)}
            installRequest={props.open ? props.mobileInstallRequest : null}
            onInstallRequestHandled={props.onMobileInstallRequestHandled}
            batteryHint={batteryHint()}
          />
        </Tabs.Content>

        <Show when={memoryShown()}>
          <Tabs.Content value="memory" class="settings-modal-tab-panel" data-tab="memory">
            <Show when={props.open && activeTab() === "memory"}>
              <Loading>
                <SettingsMemoryTab />
              </Loading>
            </Show>
          </Tabs.Content>
        </Show>

        <Tabs.Content value="updates" class="settings-modal-tab-panel" data-tab="updates">
          {preferencesLoadError()}
          <SettingsUpdatesTab
            store={updates}
            onOpenWhatsNew={props.onOpenWhatsNew}
            value={props.value}
            onUpdateSetting={updateSetting}
            selectMount={modalElement}
            serverSetting={<UpdateServerSetting />}
          />
        </Tabs.Content>
      </SettingsDialogShell>
    </Tabs.Root>
  );
}
