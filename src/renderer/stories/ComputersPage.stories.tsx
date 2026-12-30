import type { MachineMetrics, ServerSummary } from "@codebot/contracts/ipc";
import { DEFAULT_REMOTE_STREAM_SETTINGS } from "@codebot/ui/features/remote-desktop/remote-stream-settings";
import { fn } from "storybook/test";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { ComputersPageView, type ComputersPageViewProps } from "../src/features/computers/ComputersPageView";
import {
  type ComputerReading,
  type ComputerRow,
  computerSettings,
  computerStats,
  isThisComputer,
  orderComputers,
  remoteDesktopBlock,
} from "../src/features/computers/computers-model";
import { computerUsageFixture, memberUsageFixture } from "./computer-usage-fixtures";

const GB = 1024 ** 3;

function server(id: string, name: string, change: Partial<ServerSummary>): ServerSummary {
  return {
    id,
    name,
    notificationsMuted: false,
    notificationsMutedUntil: null,
    notificationLevel: "all",
    kind: "remote",
    state: "online",
    apiUrl: null,
    remoteDesktopAvailable: true,
    logoUrl: null,
    role: "owner",
    active: false,
    compatibility: {
      localAppVersion: "0.80.24",
      hostAppVersion: "0.80.24",
      localProtocol: { minimum: 1, maximum: 12 },
      hostProtocol: { minimum: 1, maximum: 12 },
      negotiatedProtocol: 12,
      capabilities: ["remote-desktop", "machine-resources-v1"],
    },
    issue: null,
    ...change,
  };
}

function metrics(cpuPercent: number, memoryUsedGb: number, memoryTotalGb: number, gpuPercent?: number): MachineMetrics {
  return {
    diskUsedBytes: 310 * GB,
    diskFreeBytes: 190 * GB,
    diskTotalBytes: 500 * GB,
    ...(gpuPercent === undefined ? {} : { gpuPercent }),
    memoryAvailableBytes: (memoryTotalGb - memoryUsedGb) * GB,
    memoryTotalBytes: memoryTotalGb * GB,
    cpuPercent,
    cpuMillicores: 8000,
    checkedAt: "2026-12-07T10:00:00.000Z",
  };
}

const fleet: { server: ServerSummary; reading?: ComputerReading }[] = [
  {
    server: server("local", "MacBook Pro", {
      kind: "local",
      role: "owner",
      active: true,
      remoteDesktopAvailable: false,
    }),
    reading: metrics(18, 11, 16, 12),
  },
  {
    server: server("mini-1", "Mac mini (office)", {
      platform: "darwin",
      usageHandoff: true,
      connectionPath: "tailscale",
    }),
    reading: metrics(42, 9, 16),
  },
  {
    server: server("mini-3", "Mac mini (home)", {
      platform: "darwin",
      usageHandoff: false,
      compatibility: {
        localAppVersion: "0.80.24",
        hostAppVersion: "0.80.24",
        localProtocol: { minimum: 1, maximum: 12 },
        hostProtocol: { minimum: 1, maximum: 12 },
        negotiatedProtocol: 12,
        capabilities: ["remote-desktop"],
      },
    }),
  },
  { server: server("mini-2", "Mac mini (studio)", { platform: "darwin", state: "offline" }) },
  {
    server: server("desk-1", "Gaming PC", { platform: "win32", connectionPath: "relay" }),
    reading: {
      ...metrics(91, 29, 32, 40),
      gpus: [
        { name: "Intel(R) UHD Graphics 770", percent: 2 },
        { name: "NVIDIA GeForce RTX 4080", percent: 78 },
        { name: "NVIDIA GeForce RTX 3060", percent: 40 },
      ],
      disks: [
        { name: "", mount: "C:", freeBytes: 380 * GB, totalBytes: 1000 * GB },
        { name: "Games", mount: "D:", freeBytes: 1200 * GB, totalBytes: 2000 * GB },
      ],
    },
  },
  {
    server: server("desk-2", "Work PC", { platform: "win32", remoteDesktopAvailable: false }),
    reading: metrics(7, 6, 16),
  },
  {
    server: server("nas", "Home server", {
      platform: "linux",
      role: "member",
      remoteDesktopAvailable: false,
      compatibility: {
        localAppVersion: "0.80.24",
        hostAppVersion: "0.80.24",
        localProtocol: { minimum: 1, maximum: 12 },
        hostProtocol: { minimum: 1, maximum: 12 },
        negotiatedProtocol: 12,
        capabilities: ["machine-resources-v1"],
      },
    }),
  },
  {
    server: server("laptop", "Old laptop", {
      platform: "linux",
      state: "error",
      issue: { code: "authentication_required", message: "Sign in again.", retryable: false },
    }),
  },
];

function rows(featureOn: boolean): ComputerRow[] {
  return orderComputers(
    fleet.map(({ server: summary, reading }) => ({
      server: summary,
      thisComputer: isThisComputer(summary),
      platform: isThisComputer(summary) ? "darwin" : (summary.platform ?? null),
      stats: computerStats(summary, reading),
      block: remoteDesktopBlock(summary, featureOn),
      settings: computerSettings(summary, isThisComputer(summary) ? true : undefined, featureOn),
    })),
  );
}

function withUsage(agents: number): ComputerRow[] {
  return rows(true).map((row) => {
    if (row.server.state !== "online" || row.server.id === "mini-3") return row;
    if (row.server.role === "member") return { ...row, usage: { kind: "reading", usage: memberUsageFixture() } };
    if (row.server.id === "desk-2") return { ...row, usage: { kind: "loading" } };
    return { ...row, usage: { kind: "reading", usage: computerUsageFixture(agents) } };
  });
}

function Preview(props: Partial<ComputersPageViewProps>) {
  const on = props.remoteDesktopOn ?? true;
  return (
    <div style={{ height: "100vh", display: "flex", "flex-direction": "column" }}>
      <ComputersPageView
        computers={props.computers ?? rows(on)}
        remoteDesktopOn={on}
        canTurnOn={props.canTurnOn ?? true}
        turningOn={false}
        checking={props.checking ?? false}
        onCheckAgain={fn()}
        opening={props.opening ?? null}
        onBack={fn()}
        onOpen={fn()}
        onOpenWindow={fn()}
        onUsageHandoff={fn()}
        onTurnOn={fn()}
        onSettingsOpen={fn()}
        onRename={async () => {}}
        onRemoteDesktopAllowed={fn()}
        streamSettings={() => DEFAULT_REMOTE_STREAM_SETTINGS}
        onStreamSettings={fn()}
        onOpenSettings={fn()}
        onRemove={fn()}
      />
    </div>
  );
}

const meta = {
  title: "Remote desktop/My computers page",
  component: Preview,
  parameters: { layout: "fullscreen" },
} satisfies Meta<typeof Preview>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {};
export const Checking: Story = { args: { checking: true } };
export const Opening: Story = { args: { opening: "mini-1" } };
export const FeatureOff: Story = { args: { remoteDesktopOn: false } };
export const FeatureOffMember: Story = { args: { remoteDesktopOn: false, canTurnOn: false } };
export const UsageByOneAgent: Story = { args: { computers: withUsage(1) } };
export const UsageByFiveAgents: Story = { args: { computers: withUsage(5) } };
export const UsageByThirtyAgents: Story = { args: { computers: withUsage(30) } };
export const OnlyThisComputer: Story = { args: { computers: rows(true).slice(0, 1) } };
