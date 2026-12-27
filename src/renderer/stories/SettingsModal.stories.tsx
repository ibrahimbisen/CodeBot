import {
  type AccountServiceCheck,
  type AvatarImageInput,
  type CentralAuthState,
  type CentralAuthUser,
  DEFAULT_ACCOUNT_SERVICE_URL,
  type MobileConnectedDevice,
  type ServerSummary,
  type UpdateStatus,
} from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";
import { Button, Toaster, toast } from "@codebot/ui";
import type { AccountServiceModel } from "@codebot/ui/features/settings/AccountServiceCard";
import { DEFAULT_GENERAL_SETTINGS, type GeneralSettingsValue } from "@codebot/ui/features/settings/app-settings";
import { createSignal, onCleanup } from "solid-js";
import { fn } from "storybook/test";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { ServerSettingsProvider } from "../src/features/servers/server-settings";
import { SettingsModal } from "../src/features/settings/SettingsModal";
import type { SettingsTab } from "../src/features/settings/settings-tabs";
import type { CodexLiveAccess } from "../src/features/speech/codex-live-access";
import { WindowPageProvider } from "../src/features/window/window-page-context";
import { LayoutProvider } from "../src/layout";
import { STORY_AGENTS, STORY_SERVERS } from "../src/preview/fixtures";
import type { MockVoiceOptions } from "../src/preview/mock-voice";
import { StoryAppProviders } from "./conversation-story-support";
import { createMockCodeBot } from "./mock-codebot";
import { SettingsPageStory } from "./settings-page-story";
import { previewStorySoundSettings } from "./sound-feedback-fixture";

const storyGeneralSettings: GeneralSettingsValue = {
  ...DEFAULT_GENERAL_SETTINGS,
  launchAtLogin: true,
  keepRunningInBackground: false,
  keepAwake: false,
  keepAwakeOnBattery: false,
  keepAwakeLidClosed: false,
  quitGuard: "working",
  restartAfterCrash: true,
  backgroundEngine: false,
};

const storyAppInfo = { name: "CodeBot", version: "0.2.1", platform: "darwin", variant: "dev" } as const;
const storyAccount: CentralAuthUser = {
  id: "user-1",
  email: "person@example.com",
  name: "Norbert",
  avatarUrl: null,
};
const storyUpdateStatus: UpdateStatus = {
  phase: "idle",
  currentVersion: "0.2.1",
  availableVersion: null,
  progress: null,
  checkedAt: null,
  message: null,
  errorCode: null,
};

function storyInitialUpdateStatus(props: {
  scheduledRestart?: UpdateStatus["scheduledRestart"];
  stagedVersion?: string;
  notInstalled?: boolean;
}): UpdateStatus {
  if (props.notInstalled)
    return {
      ...storyUpdateStatus,
      phase: "ready",
      availableVersion: "0.3.0",
      progress: 100,
      message: sourceText("error.update.notInstalled"),
    };
  if (props.scheduledRestart)
    return {
      ...storyUpdateStatus,
      phase: "ready",
      availableVersion: "0.3.0",
      scheduledRestart: props.scheduledRestart,
    };
  if (props.stagedVersion)
    return {
      ...storyUpdateStatus,
      phase: "up-to-date",
      checkedAt: new Date().toISOString(),
      stagedVersion: props.stagedVersion,
    };
  return storyUpdateStatus;
}

type AccountServiceStoryState =
  | "default"
  | "custom"
  | "checking"
  | "error"
  | "found"
  | "provider"
  | "waiting"
  | "signedIn";

const STORY_CUSTOM_SERVICE_URL = "https://account.example.com";
const STORY_SIGN_IN_DELAY_MS = 2_500;
const STORY_CHECK_DELAY_MS = 900;

function storyServiceCheck(story: AccountServiceStoryState, address: string): Promise<AccountServiceCheck> {
  if (story === "checking") return new Promise(() => undefined);
  if (story === "error") return Promise.reject(new Error(sourceText("error.auth.accountServiceNotFound")));
  const trimmed = address.trim();
  const url = new URL(trimmed.includes("://") ? trimmed : `https://${trimmed}`).origin;
  return new Promise((resolve) =>
    window.setTimeout(
      () =>
        resolve(
          story === "provider"
            ? { url, providerName: "Nextcloud", canCreateAccount: false, passwordSignIn: false }
            : { url, providerName: null, canCreateAccount: true, passwordSignIn: story !== "found" },
        ),
      STORY_CHECK_DELAY_MS,
    ),
  );
}

function storyInitialServiceState(story: AccountServiceStoryState): CentralAuthState {
  if (story === "signedIn") return { status: "signed_in", user: storyAccount };
  if (story === "waiting") return { status: "browser_sign_in" };
  return { status: "signed_out" };
}

function createStoryAccountService(story: AccountServiceStoryState): () => AccountServiceModel {
  const [state, setState] = createSignal<CentralAuthState>(storyInitialServiceState(story));
  const [url, setUrl] = createSignal<string>(
    story === "custom" ? STORY_CUSTOM_SERVICE_URL : DEFAULT_ACCOUNT_SERVICE_URL,
  );
  let signInTimer: number | undefined;
  onCleanup(() => window.clearTimeout(signInTimer));
  return () => ({
    state: state(),
    settings: { url: url(), fixedByEnvironment: false },
    onSaveUrl: async (next) => {
      setUrl(next ?? DEFAULT_ACCOUNT_SERVICE_URL);
    },
    onCheckUrl: (address) => storyServiceCheck(story, address),
    onSignIn: async () => {
      setState({ status: "browser_sign_in" });
      window.clearTimeout(signInTimer);
      signInTimer = window.setTimeout(
        () => setState({ status: "signed_in", user: storyAccount }),
        STORY_SIGN_IN_DELAY_MS,
      );
    },
    onCancelSignIn: async () => {
      window.clearTimeout(signInTimer);
      setState({ status: "signed_out" });
    },
    onPasswordSignIn: async (input) => {
      await new Promise((resolve) => window.setTimeout(resolve, STORY_CHECK_DELAY_MS));
      if (input.password !== "password") return { ok: false, problem: "wrong_password" };
      const next: CentralAuthState = { status: "signed_in", user: storyAccount };
      setState(next);
      return { ok: true, state: next };
    },
    onSignOut: async () => {
      setState({ status: "signed_out" });
    },
  });
}

const storyAgentDock = {
  server: { id: STORY_SERVERS[0].id, name: STORY_SERVERS[0].name },
  agents: STORY_AGENTS,
  hiddenAgentIds: new Set<string>(),
};

const storyBlockedPeople = [
  { userId: "blocked-1", name: "Ada Novak" },
  { userId: "blocked-2", name: null },
  { userId: "blocked-3", name: "Alexandra Montgomery-Whitfield the Third of Somewhere Far Away" },
];

function SettingsModalStory(props: {
  initialOpen: boolean;
  initialTab?: SettingsTab;
  openTab?: SettingsTab;
  scheduledRestart?: UpdateStatus["scheduledRestart"];
  stagedVersion?: string;
  notInstalled?: boolean;
  voice?: MockVoiceOptions;
  codexLiveAccess?: CodexLiveAccess;
  agentDock?: boolean;
  accountService?: AccountServiceStoryState;
  blocked?: "some" | "none" | "failed";
  access?: "owner" | "other" | "failed";
}) {
  const previousApi = window.codebot;
  const mock = createMockCodeBot(props.voice);
  if (props.blocked) {
    let people = props.blocked === "some" ? storyBlockedPeople : [];
    mock.api.chatInvitations.blocks = async () => {
      if (props.blocked === "failed") throw new Error("offline");
      return { people };
    };
    mock.api.chatInvitations.unblock = async ({ userId }) => {
      await new Promise((resolve) => setTimeout(resolve, 600));
      people = people.filter((person) => person.userId !== userId);
    };
  }
  if (props.access === "other") {
    mock.api.chatInvitations.access = async () => ({ supported: false, truncated: false, people: [] });
  } else if (props.access === "failed") {
    mock.api.chatInvitations.access = async () => {
      throw new Error("offline");
    };
  }
  window.codebot = mock.api;
  onCleanup(() => {
    mock.dispose();
    toast.dismiss();
    if (window.codebot === mock.api) window.codebot = previousApi;
  });
  const [open, setOpen] = createSignal(props.initialOpen);
  const accountService = props.accountService ? createStoryAccountService(props.accountService) : null;
  const [value, setValue] = createSignal({ ...storyGeneralSettings });
  const [updateStatus, setUpdateStatus] = createSignal<UpdateStatus>(storyInitialUpdateStatus(props));
  const [account, setAccount] = createSignal<CentralAuthUser>({ ...storyAccount });
  const [servers, setServers] = createSignal<readonly ServerSummary[]>(STORY_SERVERS);
  const updateServer = (serverId: string, change: Partial<ServerSummary>): void => {
    setServers((list) => list.map((server) => (server.id === serverId ? { ...server, ...change } : server)));
  };
  const [mobileDevices, setMobileDevices] = createSignal<MobileConnectedDevice[]>([
    {
      sessionId: "11111111-1111-4111-8111-111111111111",
      name: "Norbert’s iPhone",
      platform: "ios",
      connectedAt: Date.now() - 86_400_000,
      lastActiveAt: Date.now() - 45_000,
      via: "code",
    },
    {
      sessionId: "22222222-2222-4222-8222-222222222222",
      name: "Pixel 9",
      platform: "android",
      connectedAt: Date.now() - 3_600_000,
      lastActiveAt: Date.now() - 600_000,
      via: "link",
    },
  ]);

  async function updateAccountAvatar(image: AvatarImageInput | null): Promise<void> {
    const avatarUrl = image
      ? `data:${image.mimeType};base64,${btoa(Array.from(image.bytes, (byte) => String.fromCharCode(byte)).join(""))}`
      : null;
    setAccount((current) => ({ ...current, avatarUrl }));
  }

  async function updateAccountName(name: string): Promise<void> {
    setAccount((current) => ({ ...current, name }));
  }

  async function runUpdateAction(): Promise<void> {
    const checkedAt = new Date().toISOString();
    setUpdateStatus(
      props.stagedVersion
        ? { ...storyUpdateStatus, phase: "available", availableVersion: props.stagedVersion, checkedAt }
        : { ...storyUpdateStatus, phase: "up-to-date", checkedAt },
    );
  }

  let scanTimer: number | undefined;
  onCleanup(() => window.clearTimeout(scanTimer));
  async function createMobileConnect(): Promise<{ qrData: string; expiresAt: number }> {
    window.clearTimeout(scanTimer);
    scanTimer = window.setTimeout(() => {
      setMobileDevices((current) => [
        ...current,
        {
          sessionId: crypto.randomUUID(),
          name: "Work iPhone",
          platform: "ios",
          connectedAt: Date.now(),
          lastActiveAt: Date.now(),
          via: "code",
        },
      ]);
    }, 6_000);
    return {
      qrData:
        "codebot://mobile-connect?api=https%3A%2F%2Fapi.codebot.example&ticket=storybook-mobile-ticket_1234567890abcdef",
      expiresAt: Date.now() + 120_000,
    };
  }

  return (
    <StoryAppProviders>
      <ServerSettingsProvider>
        <WindowPageProvider>
          <LayoutProvider>
            <SettingsPageStory
              title="Settings"
              controls={
                <Button variant="outline" type="button" onClick={() => setOpen(true)}>
                  Open settings
                </Button>
              }
              onEscape={() => setOpen(false)}
            >
              {(page) => (
                <SettingsModal
                  page={page()}
                  initialTab={props.initialTab}
                  openTab={props.openTab}
                  codexLiveAccess={props.codexLiveAccess}
                  onConnectCodex={() => setOpen(false)}
                  open={open()}
                  value={value()}
                  onValueChange={(next) => {
                    previewStorySoundSettings(value(), next);
                    setValue(next);
                  }}
                  appInfo={storyAppInfo}
                  servers={servers()}
                  onSetServerNotificationLevel={async (serverId, level) =>
                    updateServer(serverId, { notificationLevel: level })
                  }
                  onSetServerMuted={async (serverId, muted, durationMs) =>
                    updateServer(serverId, {
                      notificationsMuted: muted,
                      notificationsMutedUntil: muted && durationMs !== undefined ? Date.now() + durationMs : null,
                    })
                  }
                  updateStatus={updateStatus()}
                  onCancelScheduledRestart={async () => {
                    const { scheduledRestart: _cancelled, ...rest } = updateStatus();
                    setUpdateStatus(rest);
                  }}
                  account={account()}
                  onUpdateAccountName={updateAccountName}
                  onUpdateAccountAvatar={updateAccountAvatar}
                  onSetChatColor={async (chatColor) => {
                    setAccount((current) => ({ ...current, chatColor }));
                  }}
                  onCreateMobileConnect={createMobileConnect}
                  onCancelMobileConnect={async () => {
                    window.clearTimeout(scanTimer);
                    await mock.api.auth.cancelMobileConnect();
                  }}
                  onGetMobileConnectLink={mock.api.auth.getMobileConnectLink}
                  onCreateMobileConnectLink={mock.api.auth.createMobileConnectLink}
                  onRevokeMobileConnectLink={mock.api.auth.revokeMobileConnectLink}
                  onListMobileConnectedDevices={async () => mobileDevices()}
                  onListAccountSessions={mock.api.auth.listAccountSessions}
                  onRevokeAccountSession={mock.api.auth.revokeAccountSession}
                  onRevokeMobileConnectedDevice={async (sessionId) => {
                    setMobileDevices((current) => current.filter((device) => device.sessionId !== sessionId));
                  }}
                  onGetRemoteNetworkRoute={mock.api.getRemoteNetworkRoute}
                  onSetRemoteNetworkRoute={(route) => mock.api.setRemoteNetworkRoute({ route })}
                  onUpdateAction={runUpdateAction}
                  agentDock={props.agentDock ? storyAgentDock : undefined}
                  accountService={accountService?.()}
                />
              )}
            </SettingsPageStory>
          </LayoutProvider>
          <Toaster />
        </WindowPageProvider>
      </ServerSettingsProvider>
    </StoryAppProviders>
  );
}

const meta = {
  title: "Settings/SettingsModal",
  component: SettingsModal,
  args: {
    open: false,
    value: storyGeneralSettings,
    onValueChange: fn(),
    appInfo: storyAppInfo,
    updateStatus: storyUpdateStatus,
    onUpdateAction: fn(async () => undefined),
    account: storyAccount,
    onUpdateAccountName: fn(async () => undefined),
    onUpdateAccountAvatar: fn(async () => undefined),
    onSetChatColor: fn(async () => undefined),
    onCreateMobileConnect: fn(async () => ({
      qrData:
        "codebot://mobile-connect?api=https%3A%2F%2Fapi.codebot.example&ticket=storybook-mobile-ticket_1234567890abcdef",
      expiresAt: Date.now() + 120_000,
    })),
  },
  parameters: {
    layout: "fullscreen",
    a11y: { test: "error" },
    viewport: {
      options: {
        settingsDesktop: {
          name: "Settings — 1200 × 820",
          styles: { width: "1200px", height: "820px" },
        },
        settingsNarrow: {
          name: "Settings — 640 × 720",
          styles: { width: "640px", height: "720px" },
        },
        settingsPhone: {
          name: "Settings — 420 × 760",
          styles: { width: "420px", height: "760px" },
        },
      },
    },
  },
} satisfies Meta<typeof SettingsModal>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Open: Story = {
  render: () => <SettingsModalStory initialOpen />,
};

export const Narrow: Story = {
  render: () => <SettingsModalStory initialOpen />,
  parameters: { viewport: { defaultViewport: "settingsNarrow" } },
};

export const Profile: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="profile" />,
};

export const PeopleAccessOwner: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="profile" access="owner" />,
};

export const PeopleAccessOtherAccount: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="profile" access="other" />,
};

export const PeopleAccessFailed: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="profile" access="failed" />,
};

export const BlockedPeople: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="profile" blocked="some" />,
};

export const BlockedPeopleNone: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="profile" blocked="none" />,
};

export const BlockedPeopleFailed: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="profile" blocked="failed" />,
};

export const AccountServiceDefault: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="profile" accountService="default" />,
};

export const AccountServiceCustom: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="profile" accountService="custom" />,
};

export const AccountServiceChecking: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="profile" accountService="checking" />,
};

export const AccountServiceError: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="profile" accountService="error" />,
};

export const AccountServiceFound: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="profile" accountService="found" />,
};

export const AccountServiceProvider: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="profile" accountService="provider" />,
};

export const AccountServiceWaiting: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="profile" accountService="waiting" />,
};

export const AccountServiceSignedIn: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="profile" accountService="signedIn" />,
};

export const Notifications: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="notifications" />,
};

export const Voice: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="voice" />,
};

export const Keyboard: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="keyboard" />,
};

export const MemoryUse: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="memory" />,
};

export const VoiceWhisperHungarian: Story = {
  render: () => (
    <SettingsModalStory
      initialOpen
      initialTab="voice"
      voice={{
        voiceModelsReady: ["parakeet-tdt-0.6b-v3", "whisper-turbo"],
        voiceSettings: { modelId: "whisper-turbo", language: "hu" },
      }}
    />
  ),
};

export const VoiceCohereLanguages: Story = {
  render: () => (
    <SettingsModalStory
      initialOpen
      initialTab="voice"
      voice={{
        voiceModelsReady: ["parakeet-tdt-0.6b-v3", "cohere-transcribe-03-2026"],
        voiceSettings: { modelId: "cohere-transcribe-03-2026", language: "hu" },
      }}
    />
  ),
};

export const VoiceRetiredBarkInUse: Story = {
  render: () => (
    <SettingsModalStory
      initialOpen
      initialTab="voice"
      voice={{
        voiceModelsReady: ["parakeet-tdt-0.6b-v3", "bark-3.0-plus"],
        voiceSettings: { modelId: "bark-3.0-plus", language: "automatic" },
      }}
    />
  ),
};

export const VoiceModelsDownloaded: Story = {
  render: () => (
    <SettingsModalStory
      initialOpen
      initialTab="voice"
      voice={{ voiceModelsReady: ["parakeet-tdt-0.6b-v3", "parakeet-unified-en-0.6b"], speechModelReady: true }}
    />
  ),
};

export const VoiceCodexSignIn: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="voice" codexLiveAccess="signIn" />,
};

export const MobileConnect: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="mobile-connect" />,
};

export const AgentDock: Story = {
  render: () => <SettingsModalStory initialOpen agentDock initialTab="agent-dock" />,
};

export const ScheduledRemoteUpdate: Story = {
  render: () => (
    <SettingsModalStory
      initialOpen
      initialTab="updates"
      scheduledRestart={{ requestedBy: "Ada Lovelace", mode: "when-idle", waitingFor: ["agent-turn"] }}
    />
  ),
};

export const StagedRollout: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="updates" stagedVersion="0.3.0" />,
};

export const UpdateNotInstalled: Story = {
  render: () => <SettingsModalStory initialOpen initialTab="updates" notInstalled />,
};

export const Interactive: Story = {
  render: () => <SettingsModalStory initialOpen={false} />,
};
