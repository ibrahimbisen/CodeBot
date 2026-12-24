import { accountUsageCardRows, accountUsageProviderRows } from "@codebot/ui/features/account/account-usage-view";
import { ServerMenu } from "@codebot/ui/features/servers/ServerMenu";
import { ServerRail, serverStackRows } from "@codebot/ui/features/servers/ServerRail";
import { HelpMenu } from "@codebot/ui/features/updates/HelpMenu";
import {
  type CustomAgentUsageRailRow,
  type MediaCreditsRailRow,
  PageRail,
  type PageRailHideableItem,
  type PageRailPage,
  type PageRailPinnablePage,
  type PageRailProps,
} from "@codebot/ui/features/window/PageRail";
import { useText } from "@codebot/ui/text";
import { createSignal, Show } from "solid-js";
import { fn } from "storybook/test";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { STORY_SERVERS } from "./fixtures";

const nowSeconds = Math.floor(Date.now() / 1_000);

const usageRows = accountUsageProviderRows({
  limits: [
    {
      id: "codex",
      primary: { usedPercent: 28, windowDurationMins: 300, resetsAt: nowSeconds + 2 * 3_600 },
      secondary: { usedPercent: 15, windowDurationMins: 10_080, resetsAt: nowSeconds + 4 * 86_400 },
    },
    {
      id: "cursor",
      primary: { usedPercent: 37, windowDurationMins: 43_200, resetsAt: nowSeconds + 18 * 86_400 },
      secondary: { usedPercent: 82, windowDurationMins: 43_200, resetsAt: nowSeconds + 18 * 86_400 },
      tertiary: { usedPercent: 60, windowDurationMins: 43_200, resetsAt: nowSeconds + 18 * 86_400 },
    },
  ],
});

const sharedQuotaRows = accountUsageProviderRows({
  limits: [
    {
      id: "grok",
      primary: null,
      secondary: { usedPercent: 64, windowDurationMins: 10_080, resetsAt: nowSeconds + 3 * 86_400 },
    },
    {
      id: "cursor",
      primary: { usedPercent: 64, windowDurationMins: 43_200, resetsAt: nowSeconds + 18 * 86_400 },
      secondary: null,
      sharedQuotaWith: "grok",
    },
  ],
});

const readFailedRows = accountUsageProviderRows({
  limits: [
    {
      id: "codex",
      primary: { usedPercent: 28, windowDurationMins: 300, resetsAt: nowSeconds + 2 * 3_600 },
      secondary: { usedPercent: 15, windowDurationMins: 10_080, resetsAt: nowSeconds + 4 * 86_400 },
    },
    { id: "grok", primary: null, secondary: null, readFailed: true },
  ],
});

const account = (id: string, label: string) =>
  ({ id, label, email: `${label.toLowerCase()}@example.com`, state: "connected", message: null }) as const;
const window5h = (usedPercent: number) => ({ usedPercent, windowDurationMins: 300, resetsAt: nowSeconds + 7_200 });
const windowWeek = (usedPercent: number) => ({
  usedPercent,
  windowDurationMins: 10_080,
  resetsAt: nowSeconds + 4 * 86_400,
});

const manyAccountRows = accountUsageProviderRows(
  {
    limits: [
      { id: "codex", primary: window5h(28), secondary: windowWeek(41) },
      { id: "codex", accountId: "a1a2b3c4d5e6f7081", primary: window5h(74), secondary: windowWeek(58) },
      { id: "codex", accountId: "a2a2b3c4d5e6f7082", primary: window5h(6), secondary: windowWeek(12) },
      { id: "claude", primary: window5h(91), secondary: windowWeek(64) },
      { id: "claude", accountId: "a3a2b3c4d5e6f7083", primary: window5h(35), secondary: windowWeek(20) },
      { id: "claude", accountId: "a4a2b3c4d5e6f7084", primary: window5h(52), secondary: windowWeek(97) },
      { id: "grok", primary: null, secondary: windowWeek(22) },
      { id: "cursor", primary: windowWeek(37), secondary: windowWeek(82) },
      { id: "antigravity", primary: window5h(15), secondary: windowWeek(30) },
      { id: "kimi", primary: window5h(44), secondary: windowWeek(18) },
    ],
  },
  [
    {
      id: "codex",
      state: "available",
      accounts: [
        account("default", "Personal"),
        account("a1a2b3c4d5e6f7081", "Work"),
        account("a2a2b3c4d5e6f7082", "Client"),
      ],
    },
    {
      id: "claude",
      state: "available",
      accounts: [
        account("default", "Personal"),
        account("a3a2b3c4d5e6f7083", "Team"),
        account("a4a2b3c4d5e6f7084", "Client"),
      ],
    },
  ],
);

const claude = (emails: ReadonlyArray<readonly [string, "connected" | "signed-out"]>, inUse: string) => [
  {
    id: "claude",
    state: "available",
    accounts: emails.map(([email, state], index) => ({
      id: index === 0 ? "default" : `added-${index}`,
      label: null,
      email,
      state,
      message: null,
    })),
    accountPool: { inUse, leftOut: [] },
  },
];
const claudeRows = (providers: ReturnType<typeof claude>, used: readonly number[]) => {
  const rows = accountUsageProviderRows(
    {
      limits: used.map((usedPercent, index) => ({
        id: "claude",
        ...(index === 0 ? {} : { accountId: `added-${index}` }),
        primary: null,
        secondary: windowWeek(usedPercent),
        groups: [
          { name: "All models", models: [], primary: null, secondary: windowWeek(usedPercent) },
          {
            name: "Fable",
            models: ["fable"],
            primary: null,
            secondary: windowWeek(index === 1 && usedPercent === 0 ? 70 : 0),
          },
        ],
      })),
    },
    providers,
  );
  return { rows, accounts: accountUsageCardRows(rows, providers) };
};
const thisComputer = claudeRows(
  claude(
    [
      ["alex@example.com", "connected"],
      ["sam@example.com", "connected"],
      ["robin@example.com", "signed-out"],
    ],
    "added-1",
  ),
  [73, 20],
);
const otherComputers: PageRailProps["computersUsage"] = {
  thisComputer: "This computer",
  others: [
    {
      id: "mini",
      name: "Mac Mini",
      platform: "darwin",
      status: "ready",
      rows: claudeRows(claude([["kim@example.com", "connected"]], "default"), [71]).rows,
    },
    {
      id: "windows",
      name: "Windows Server",
      status: "ready",
      rows: claudeRows(
        claude(
          [
            ["alex@example.com", "connected"],
            ["jordan@example.com", "connected"],
          ],
          "default",
        ),
        [64, 0],
      ).accounts,
    },
    { id: "linux", name: "Linux Server", platform: "linux", status: "offline", rows: [] },
  ],
};

const customAgentUsage: CustomAgentUsageRailRow[] = [
  { id: "devin", name: "Devin", text: "Plan: Team\nACUs used this cycle: 42 of 250\nThe cycle resets in 12 days." },
];

const teamCredits: MediaCreditsRailRow[] = [
  { key: "sunra", provider: "sunra", name: "Sunra", available: 120, quota: 500 },
];

const personalCredits: MediaCreditsRailRow[] = [
  { key: "sunra", provider: "sunra", name: "Sunra", available: 2140, quota: null },
];

const bothCredits: MediaCreditsRailRow[] = [
  ...teamCredits,
  { key: "higgsfield", provider: "higgsfield", name: "Higgsfield", available: 860, quota: null, number: 1 },
];

const twoAccountCredits: MediaCreditsRailRow[] = [
  { key: "higgsfield:first", provider: "higgsfield", name: "Higgsfield", available: 860, quota: null, number: 1 },
  { key: "higgsfield:second", provider: "higgsfield", name: "Higgsfield 2", available: 95, quota: null, number: 2 },
];

const lowCredits: MediaCreditsRailRow[] = [
  { key: "sunra", provider: "sunra", name: "Sunra", available: 140, quota: 2000 },
  { key: "higgsfield", provider: "higgsfield", name: "Higgsfield", available: 0, quota: null },
];

const TWELVE_SERVERS = Array.from({ length: 12 }, (_, index) => ({
  ...STORY_SERVERS[0],
  id: `stack-${index + 1}`,
  name: `Server ${index + 1}`,
  kind: index === 0 ? ("local" as const) : ("remote" as const),
  active: index === 0,
}));

function RailPreview(props: {
  serverStack?: boolean;
  updateReady?: boolean;
  logo?: PageRailProps["logo"];
  customAgentUsage?: readonly CustomAgentUsageRailRow[];
  usageRows?: PageRailProps["usageRows"];
  usageAccounts?: PageRailProps["usageAccounts"];
  computersUsage?: PageRailProps["computersUsage"];
  mediaCredits?: readonly MediaCreditsRailRow[];
  hiddenItems?: readonly PageRailHideableItem[];
  crm?: boolean;
  browserTabCount?: number;
}) {
  const { t } = useText();
  const [current, setCurrent] = createSignal<PageRailPage | null>("agents");
  const [pinned, setPinned] = createSignal<readonly PageRailPinnablePage[]>([
    "usage",
    ...(props.crm ? (["crm"] as const) : []),
    ...(props.browserTabCount === undefined ? [] : (["browsers"] as const)),
  ]);
  const [hidden, setHidden] = createSignal<readonly PageRailHideableItem[]>(props.hiddenItems ?? []);
  function crmAction(): (() => void) | undefined {
    if (!props.crm) return undefined;
    return () => setCurrent("crm");
  }
  function crmConnectorsAction(): (() => void) | undefined {
    if (!props.crm) return undefined;
    return () => setCurrent("crm");
  }
  return (
    <div class="app-window" style={{ height: "100vh" }}>
      <div style={{ display: "flex", height: "100vh" }}>
        <PageRail
          hidden={false}
          current={current()}
          pinned={pinned()}
          onPinChange={(page, pin) =>
            setPinned((pages) => (pin ? [...pages, page] : pages.filter((other) => other !== page)))
          }
          usageRows={props.usageRows ?? usageRows}
          usageAccounts={props.usageAccounts}
          computersUsage={props.computersUsage}
          customAgentUsage={props.customAgentUsage}
          mediaCredits={props.mediaCredits}
          onMediaCredits={fn()}
          onAgents={() => setCurrent("agents")}
          onSchedule={() => setCurrent("schedule")}
          onUsage={() => setCurrent("usage")}
          onBrowsers={props.browserTabCount === undefined ? undefined : () => setCurrent("browsers")}
          browserTabCount={props.browserTabCount}
          onCrm={crmAction()}
          onCrmConnectors={crmConnectorsAction()}
          hiddenItems={hidden()}
          onHiddenChange={(item, hide) =>
            setHidden((items) => (hide ? [...items, item] : items.filter((other) => other !== item)))
          }
          onMarketplace={fn()}
          onSettings={() => setCurrent("settings")}
          settingsNotice={props.updateReady ? t("account.update.ready") : undefined}
          logo={props.logo}
          serverStackRows={props.serverStack ? serverStackRows({ servers: TWELVE_SERVERS }) : undefined}
          server={
            <Show
              when={props.serverStack}
              fallback={
                <ServerMenu
                  rail
                  serverName={STORY_SERVERS.find((server) => server.active)?.name ?? ""}
                  servers={STORY_SERVERS}
                  view="menu"
                  onViewChange={fn()}
                  onSelect={fn()}
                  onAdd={fn()}
                  onSetMuted={fn()}
                  onOpenNotificationSettings={fn()}
                  onOpenSettings={fn()}
                />
              }
            >
              <ServerRail
                stacked={{ view: "stack", onViewChange: fn() }}
                servers={TWELVE_SERVERS}
                onSelect={fn()}
                onReorder={fn()}
                onAdd={fn()}
                addCreatesServer
              />
            </Show>
          }
          help={
            <HelpMenu
              news={[]}
              triggerClass="window-rail-button"
              onOpenWhatsNew={fn()}
              onOpenChangelog={fn()}
              onOpenGuides={fn()}
              onReportProblem={fn()}
              onSendFeedback={fn()}
            />
          }
        />
      </div>
    </div>
  );
}

const meta = {
  title: "Window/PageRail",
  component: RailPreview,
} satisfies Meta<typeof RailPreview>;

export default meta;

type Story = StoryObj<typeof meta>;

export const Default: Story = {};

export const SettingsNotice: Story = {
  args: { updateReady: true },
};

export const CustomAgentUsage: Story = {
  args: { customAgentUsage },
};

export const SharedQuota: Story = {
  args: { usageRows: sharedQuotaRows },
};

export const UsageReadFailed: Story = {
  args: { usageRows: readFailedRows },
};

export const ManyAccounts: Story = {
  args: { usageRows: manyAccountRows },
};

export const ServerStackManyAccounts: Story = {
  args: { usageRows: manyAccountRows, serverStack: true },
};

export const AccountsOfComputers: Story = {
  args: { usageRows: thisComputer.rows, usageAccounts: thisComputer.accounts, computersUsage: otherComputers },
};

const oneAccount = claudeRows(claude([["alex@example.com", "connected"]], "default"), [73]);
const fiveAccounts = claudeRows(
  claude(
    [
      ["alex@example.com", "connected"],
      ["sam@example.com", "connected"],
      ["jordan@example.com", "connected"],
      ["kim@example.com", "connected"],
      ["robin@example.com", "signed-out"],
    ],
    "added-1",
  ),
  [73, 20, 96, 45],
);
const eightAccounts = claudeRows(
  claude(
    ["alex", "sam", "jordan", "kim", "robin", "casey", "drew", "morgan"].map(
      (person) => [`${person}@example.com`, "connected"] as const,
    ),
    "added-1",
  ),
  [73, 20, 96, 45, 10, 66, 88, 0],
);

const threeElsewhere = otherComputers;
const fiveElsewhere: PageRailProps["computersUsage"] = {
  thisComputer: "This computer",
  others: [
    ...(otherComputers?.others ?? []),
    {
      id: "studio",
      name: "Studio Server",
      platform: "linux",
      status: "ready",
      rows: claudeRows(
        claude(
          [
            ["casey@example.com", "connected"],
            ["drew@example.com", "connected"],
          ],
          "added-1",
        ),
        [96, 31],
      ).accounts,
    },
  ],
};

export const ColumnsOneAndThree: Story = {
  args: { usageRows: oneAccount.rows, usageAccounts: oneAccount.accounts, computersUsage: threeElsewhere },
};

export const ColumnsThreeAndFive: Story = {
  args: { usageRows: thisComputer.rows, usageAccounts: thisComputer.accounts, computersUsage: fiveElsewhere },
};

export const OneAccountRing: Story = {
  args: { usageRows: oneAccount.rows, usageAccounts: oneAccount.accounts },
};

export const TwoAccountRings: Story = {
  args: {
    usageRows: thisComputer.rows,
    usageAccounts: thisComputer.accounts.slice(0, 2),
    computersUsage: otherComputers,
  },
};

export const FiveAccountRings: Story = {
  args: { usageRows: fiveAccounts.rows, usageAccounts: fiveAccounts.accounts, computersUsage: otherComputers },
};

export const EightAccountRings: Story = {
  args: { usageRows: eightAccounts.rows, usageAccounts: eightAccounts.accounts, computersUsage: otherComputers },
};

export const WebLogo: Story = {
  args: { logo: { variant: "production", href: "/" } },
};

export const DesktopLogo: Story = {
  args: { logo: { variant: "production" } },
};

export const HiddenItems: Story = {
  args: { hiddenItems: ["marketplace", "help"] },
};

export const MediaCreditsQuota: Story = {
  args: { mediaCredits: teamCredits },
};

export const MediaCreditsPersonal: Story = {
  args: { mediaCredits: personalCredits },
};

export const MediaCreditsTwoServices: Story = {
  args: { mediaCredits: bothCredits },
};

export const MediaCreditsTwoAccounts: Story = {
  args: { mediaCredits: twoAccountCredits },
};

export const MediaCreditsLow: Story = {
  args: { mediaCredits: lowCredits },
};

export const CrmMenu: Story = {
  args: { crm: true },
};

export const BrowsersBadge: Story = {
  args: { browserTabCount: 3 },
};

export const BrowsersNoTabs: Story = {
  args: { browserTabCount: 0 },
};
