import {
  type AccountUsageLimit,
  type CodeBotDesktopApi,
  emptyAnalyticsTotals,
  type HostAnalytics,
  type MachineMetrics,
  type ProviderAccountStatus,
} from "@codebot/contracts/ipc";
import { UsageMachineMeter } from "@codebot/ui/features/usage/UsageMachineMeter";
import { onCleanup } from "solid-js";
import { fn } from "storybook/test";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { LeftoverSection } from "../src/features/leftover/LeftoverSection";
import { AgentUsagePanel } from "../src/features/usage/AgentUsagePanel";
import { AllAccountsList } from "../src/features/usage/AllAccountsSection";
import type { AllAccountsPort } from "../src/features/usage/all-accounts";
import { STORY_AGENT_STATUS } from "../src/preview/fixtures";
import { mockHostAnalytics } from "../src/preview/mock-agent-analytics";
import { StoryAppProviders } from "./conversation-story-support";
import { createMockCodeBot } from "./mock-codebot";

function UsageStory(props: {
  state: "ready" | "empty" | "partial" | "loading" | "error" | "unsupported" | "large" | "small" | "long";
  narrow?: boolean;
  agentId?: string;
  machine?: "normal" | "high";
  leftover?: "all" | "weekly-only";
  allAccounts?: boolean;
}) {
  const previous = window.codebot;
  const mock = createMockCodeBot();
  window.codebot = mock.api;
  mock.api.agent.getHostAnalytics = async (input) => {
    if (props.state === "error") throw new Error("Host is offline.");
    if (props.state === "unsupported") return null;
    if (props.state === "loading") return new Promise<HostAnalytics>(() => {});
    const data = mockHostAnalytics(input, [
      { id: "chief", provider: "codex", model: "gpt-6-astra" },
      { id: "research", provider: "claude", model: "claude-sonnet-5" },
      { id: "sales-outbound", provider: "grok", model: "grok-4.6" },
    ]);
    const factor = props.state === "large" ? 100_000 : props.state === "small" ? 0.0001 : 1;
    data.totals.estimatedCostUsd = (data.totals.estimatedCostUsd ?? 0) * factor;
    data.daily = data.daily.map((day) => ({
      ...day,
      estimatedCostUsd: day.estimatedCostUsd === null ? null : day.estimatedCostUsd * factor,
    }));
    data.models = data.models.map((model) => ({
      ...model,
      model: props.state === "long" ? `${model.model}-long-context-experimental-model-name` : model.model,
      estimatedCostUsd: model.estimatedCostUsd === null ? null : model.estimatedCostUsd * factor,
    }));
    data.agents = data.agents.map((agent) => ({
      ...agent,
      estimatedCostUsd: agent.estimatedCostUsd === null ? null : agent.estimatedCostUsd * factor,
    }));
    data.providerDaily = data.providerDaily.map((cell) => ({
      ...cell,
      estimatedCostUsd: cell.estimatedCostUsd === null ? null : cell.estimatedCostUsd * factor,
    }));
    if (props.state === "empty")
      return { ...data, totals: emptyAnalyticsTotals(), models: [], daily: [], agents: [], providerDaily: [] };
    if (props.state === "partial")
      return { ...data, totals: { ...data.totals, missingUsageTurns: 3, unpricedRecords: 2 } };
    return data;
  };
  if (props.leftover === "weekly-only") {
    const overview = mock.api.leftover.overview;
    mock.api.leftover.overview = async (serverId) => {
      const current = await overview(serverId);
      return {
        ...current,
        people: current.people.map((person) => ({
          ...person,
          accounts: person.accounts.map((account) => ({ ...account, fiveHour: null })),
        })),
      };
    };
  }
  onCleanup(() => {
    mock.dispose();
    if (window.codebot === mock.api) window.codebot = previous;
  });
  const machine = () => {
    const load = props.machine;
    return load && <UsageMachineMeter metrics={machineMetrics(load)} onOpenStorage={fn()} />;
  };
  const panel = () => (
    <main
      style={{
        width: props.narrow ? "390px" : "100%",
        height: "900px",
        overflow: "hidden",
        background: "var(--codebot-bg-canvas)",
      }}
    >
      <AgentUsagePanel
        hostName="Local host"
        serverId="local"
        agentId={props.agentId}
        onBack={fn()}
        machine={machine()}
        leftover={
          props.allAccounts ? (
            <AllAccountsList port={allAccountsPort(mock.api)} />
          ) : props.leftover ? (
            <LeftoverSection serverId="local" port={mock.api} />
          ) : undefined
        }
      />
    </main>
  );
  return props.leftover || props.allAccounts ? <StoryAppProviders>{panel()}</StoryAppProviders> : panel();
}

function allAccountsPort(api: CodeBotDesktopApi): AllAccountsPort {
  const now = Math.floor(Date.now() / 1_000);
  const usageWindow = (usedPercent: number, windowDurationMins: number, hours: number) => ({
    usedPercent,
    windowDurationMins,
    resetsAt: now + hours * 3_600,
  });
  const claude = (week: number, fable: number, accountKey: string, minutes: number): AccountUsageLimit => ({
    id: "claude",
    primary: usageWindow(12, 300, 3),
    secondary: usageWindow(week, 10_080, 90),
    groups: [
      {
        name: "All models",
        models: [],
        primary: usageWindow(12, 300, 3),
        secondary: usageWindow(week, 10_080, 90),
      },
      { name: "Fable", models: [], primary: null, secondary: usageWindow(fable, 10_080, 90) },
    ],
    accountKey,
    readAt: now - minutes * 60,
  });
  const account = (id: string, email: string, state: ProviderAccountStatus["state"]): ProviderAccountStatus => ({
    id,
    label: null,
    email,
    state,
    message: null,
  });
  const accounts = [
    account("default", "person@example.com", "connected"),
    account("a0000000000000001", "studio.research.and.operations@example.com", "connected"),
    account("a0000000000000002", "archive@example.com", "signed-out"),
    account("a0000000000000003", "lab@example.com", "error"),
  ];
  return {
    ...api,
    agent: {
      getStatus: async () => ({
        ...STORY_AGENT_STATUS,
        providers: [
          { id: "claude", state: "available", version: null, message: null, email: "person@example.com" },
          { id: "codex", state: "sign-in-required", version: null, message: null },
        ],
      }),
      getUsage: async () => ({ limits: [claude(64, 81, "person", 2)] }),
    },
    providerAdmin: {
      accounts: async () => ({ providers: [{ provider: "claude", accounts }], agents: [] }),
      accountUsage: async () => ({
        signIns: [claude(64, 81, "person", 4)],
        limits: [{ ...claude(93, 97, "studio", 130), accountId: "a0000000000000001" }],
      }),
    },
  };
}

const GB = 1024 ** 3;

function machineMetrics(load: "normal" | "high"): MachineMetrics {
  return {
    diskUsedBytes: 31 * GB,
    diskFreeBytes: 45 * GB,
    diskTotalBytes: 76 * GB,
    memoryAvailableBytes: Math.round((load === "high" ? 0.3 : 2.5) * GB),
    memoryTotalBytes: Math.round(7.6 * GB),
    cpuPercent: load === "high" ? 94 : 37,
    cpuMillicores: 4000,
    checkedAt: "2026-11-04T12:00:00.000Z",
  };
}

const meta = {
  title: "Agents/Usage",
  component: UsageStory,
  args: { state: "ready" },
} satisfies Meta<typeof UsageStory>;
export default meta;
type Story = StoryObj<typeof meta>;
export const Usage: Story = {};
export const Empty: Story = { args: { state: "empty" } };
export const Partial: Story = { args: { state: "partial" } };
export const Loading: Story = { args: { state: "loading" } };
export const ErrorState: Story = { args: { state: "error" } };
export const Unsupported: Story = { args: { state: "unsupported" } };

export const Narrow: Story = { args: { narrow: true } };
export const LargeNumbers: Story = { args: { state: "large" } };
export const SmallCosts: Story = { args: { state: "small" } };
export const LongModelNames: Story = { args: { state: "long", narrow: true } };

export const SingleAgent: Story = { args: { agentId: "chief" } };

export const Machine: Story = { args: { machine: "normal" } };
export const MachineHigh: Story = { args: { machine: "high" } };
export const MachineNarrow: Story = { args: { machine: "normal", narrow: true } };

export const Leftover: Story = { args: { state: "partial", leftover: "all" } };
export const LeftoverWeeklyOnly: Story = { args: { state: "partial", leftover: "weekly-only" } };

export const AllAccounts: Story = { args: { allAccounts: true } };
export const AllAccountsNarrow: Story = { args: { allAccounts: true, narrow: true } };
