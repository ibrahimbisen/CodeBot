import type { ChannelSummary, HiddenAgent, SidebarLayoutSnapshot } from "@codebot/contracts/ipc";
import { Button } from "@codebot/ui";
import type { AvatarMood } from "@codebot/ui/bloub-avatar";
import type { ThreadItem } from "@codebot/ui/features/conversation/threads/thread-types";
import { Sidebar } from "@codebot/ui/features/sidebar/Sidebar";
import type { SidebarInvitation } from "@codebot/ui/features/sidebar/SidebarInvitationCard";
import { SidebarMachineCard } from "@codebot/ui/features/sidebar/SidebarMachineCard";
import { SidebarStorageCard } from "@codebot/ui/features/sidebar/SidebarStorageCard";
import { normalizeSidebarPinnedItems, type SidebarPinnedItem } from "@codebot/ui/features/sidebar/sidebar-pins";
import {
  SIDEBAR_HIDDEN_GROUP_OPEN_ID,
  type SidebarAgentState,
  type SidebarAgentThreads,
} from "@codebot/ui/features/sidebar/sidebar-types";
import type { JSX } from "@solidjs/web";
import { createSignal, For, untrack } from "solid-js";
import { fn } from "storybook/test";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { toSidebarInvitations } from "../src/features/invitations/InvitationCards";
import { createInvitationsStore } from "../src/features/invitations/invitations-store";
import { defaultSidebarLayout } from "../src/features/sidebar/sidebar-sections";
import { applySidebarLayoutAction } from "../src/preview/mock-sidebar-layout";
import { requireFixture, STORY_AGENTS, STORY_DIRECT_THREADS, STORY_PRESENCE, STORY_SERVERS } from "./fixtures";
import { SettledArgs } from "./settled-args";

const agentStates: Record<string, SidebarAgentState> = {
  chief: { kind: "working" },
  research: { kind: "unread", count: 3 },
  sales: { kind: "routine", phase: "running", count: 1 },
};

const agentMoods: Record<string, AvatarMood> = {
  chief: "working",
  research: "waiting",
  sales: "working",
};

const sidebarAgents = STORY_AGENTS.map((agent) => {
  if (agent.id === "chief") return { ...agent, title: "CEO" };
  if (agent.id === "research") return { ...agent, title: "Analyst" };
  if (agent.id === "sales") return { ...agent, name: "Sales", title: "Growth" };
  return agent;
});

const pinnedOne: SidebarPinnedItem[] = [{ kind: "agent", id: "chief" }];
const pinnedTwo: SidebarPinnedItem[] = [...pinnedOne, { kind: "agent", id: "research" }];
const pinnedThree: SidebarPinnedItem[] = [...pinnedTwo, { kind: "agent", id: "sales" }];
const pinnedFour: SidebarPinnedItem[] = [...pinnedThree, { kind: "agent", id: "stress-agent-1" }];
const pinnedFive: SidebarPinnedItem[] = [...pinnedFour, { kind: "agent", id: "stress-agent-2" }];
const pinnedSix: SidebarPinnedItem[] = [...pinnedFive, { kind: "agent", id: "stress-agent-3" }];
const longLabelAgents = sidebarAgents.map((agent) =>
  agent.id === "chief"
    ? {
        ...agent,
        name: "Strategic Operations Coordinator",
        title: "Executive Planning and Delivery Partner",
      }
    : agent,
);
const demoSectionId = "11111111-1111-4111-8111-111111111111";
const emptySectionId = "22222222-2222-4222-8222-222222222222";
const sectionedLayout: SidebarLayoutSnapshot = {
  revision: 1,
  sections: [
    { id: demoSectionId, name: "Core team" },
    { id: emptySectionId, name: "Empty section" },
  ],
  order: ["people", demoSectionId, "unassigned", emptySectionId],
  agentAssignments: { chief: demoSectionId, research: demoSectionId },
  agentOrder: ["chief", "research", "sales"],
};
const userHiddenAgents: HiddenAgent[] = [
  { agentId: "research", hiddenAt: "2026-09-28T09:00:00.000Z" },
  { agentId: "sales", hiddenAt: "2026-10-02T15:30:00.000Z" },
];
const longSectionLayout: SidebarLayoutSnapshot = {
  revision: 1,
  sections: [
    {
      id: demoSectionId,
      name: "International Research and Strategic Operations Group",
    },
  ],
  order: [demoSectionId, "people", "unassigned"],
  agentAssignments: { chief: demoSectionId },
  agentOrder: ["chief", "research", "sales"],
};
const stressSectionIds = Array.from({ length: 6 }, (_, index) => `44444444-4444-4444-8444-44444444444${index}`);
const stressAgents = [
  ...sidebarAgents,
  ...Array.from({ length: 27 }, (_, index) => {
    const source = sidebarAgents[index % sidebarAgents.length] ?? sidebarAgents[0];
    return {
      ...source,
      id: `stress-agent-${index + 1}`,
      name: `Agent ${index + 1}`,
      threadId: `stress-thread-${index + 1}`,
      avatarSeed: `stress-agent-${index + 1}`,
      preview: `Active task ${index + 1}`,
    };
  }),
];
function stressSectionId(index: number): string {
  return requireFixture(stressSectionIds[index % stressSectionIds.length], "Stress section");
}
const stressLayout: SidebarLayoutSnapshot = {
  revision: 1,
  sections: stressSectionIds.map((id, index) => ({ id, name: `Team ${index + 1}` })),
  order: ["people", ...stressSectionIds, "unassigned"],
  agentAssignments: Object.fromEntries(
    stressAgents.slice(0, -3).map((agent, index) => [agent.id, stressSectionId(index)]),
  ),
  agentOrder: stressAgents.map((agent) => agent.id),
};

const channelSizes = [
  { name: "Solo", size: 1 },
  { name: "Pair", size: 2 },
  { name: "Trio", size: 3 },
  { name: "Quad", size: 4 },
  { name: "All hands", size: 6 },
  { name: "Company", size: 13 },
];
const storyChannels: ChannelSummary[] = channelSizes.map(({ name, size }, index) => ({
  id: `channel-${size}`,
  name,
  title: "",
  instructions: "",
  members: stressAgents.slice(index, index + size).map((agent) => ({ agentId: agent.id })),
  leadAgentId: null,
  archived: false,
  revision: 1,
  createdAt: "2026-01-01T09:00:00.000Z",
  unreadCount: size === 2 ? 4 : 0,
  activeTasks: size === 6 ? 1 : 0,
  lastMessage:
    size === 1 ? null : { at: "2026-01-01T10:00:00.000Z", text: `${size} members here`, authorName: "Agent 1" },
}));

const args: Parameters<typeof Sidebar>[0] = {
  serverName: "Local",
  onOpenServerSettings: fn(),
  agents: sidebarAgents,
  activeAgentId: "chief",
  people: STORY_PRESENCE.members,
  directThreads: STORY_DIRECT_THREADS,
  activeDirectMemberId: null,
  agentStates,
  agentMoods,
  layout: defaultSidebarLayout(),
  collapsedSectionIds: [],
  onMutateLayout: fn(async () => undefined),
  onToggleSection: fn(),
  pinnedItems: pinnedThree,
  peopleOrder: [],
  onPin: fn(),
  onUnpin: fn(),
  onReorderPinned: fn(),
  onReorderPeople: fn(),
  onSelectAgent: fn(),
  onSelectPerson: fn(),
  onCreateAgent: fn(),
  onEditAgent: fn(),
  onDeleteAgent: async () => undefined,
  compact: false,
  onExpand: fn(),
  onOpenSearch: fn(),
  onOpenMarketplace: fn(),
  onChatOrderChange: fn(),
  onTabIdsChange: fn(),
};

function InteractiveSidebar(props: Parameters<typeof Sidebar>[0]) {
  const [pinnedItems, setPinnedItems] = createSignal(untrack(() => props.pinnedItems));
  const [peopleOrder, setPeopleOrder] = createSignal(untrack(() => props.peopleOrder));
  const [layout, setLayout] = createSignal(untrack(() => props.layout));
  const [collapsedSectionIds, setCollapsedSectionIds] = createSignal(untrack(() => props.collapsedSectionIds));
  const [hiddenAgents, setHiddenAgents] = createSignal(untrack(() => props.userHiddenAgents ?? []));
  const [chatOrder, setChatOrder] = createSignal(untrack(() => props.chatOrder));
  const [tabIds, setTabIds] = createSignal(untrack(() => props.tabIds));
  const [activeAgentId, setActiveAgentId] = createSignal(untrack(() => props.activeAgentId));
  const [readAgentIds, setReadAgentIds] = createSignal<ReadonlySet<string>>(new Set());
  const [mutedAgentIds, setMutedAgentIds] = createSignal<ReadonlySet<string>>(
    untrack(() => props.mutedAgentIds ?? new Set()),
  );
  const onHideAgent = untrack(() => props.onHideAgent);
  const onRestoreAgent = untrack(() => props.onRestoreAgent);
  return (
    <Sidebar
      {...props}
      activeAgentId={activeAgentId()}
      agentStates={Object.fromEntries(
        Object.entries(props.agentStates).filter(
          ([agentId, state]) => state.kind !== "unread" || !readAgentIds().has(agentId),
        ),
      )}
      onSelectAgent={(agentId) => {
        setActiveAgentId(agentId);
        setReadAgentIds((current) => new Set(current).add(agentId));
        props.onSelectAgent(agentId);
      }}
      userHiddenAgents={hiddenAgents()}
      mutedAgentIds={mutedAgentIds()}
      onSetAgentMuted={(agentId, muted) =>
        setMutedAgentIds((current) => {
          const next = new Set(current);
          if (muted) next.add(agentId);
          else next.delete(agentId);
          return next;
        })
      }
      onHideAgent={
        onHideAgent &&
        ((agentId) => {
          setHiddenAgents((current) => [...current, { agentId, hiddenAt: new Date().toISOString() }]);
          onHideAgent(agentId);
        })
      }
      onRestoreAgent={
        onRestoreAgent &&
        ((agentId) => {
          setHiddenAgents((current) => current.filter((entry) => entry.agentId !== agentId));
          onRestoreAgent(agentId);
        })
      }
      layout={layout()}
      chatOrder={chatOrder()}
      onChatOrderChange={(order) => {
        setChatOrder(order);
        props.onChatOrderChange?.(order);
      }}
      tabIds={tabIds()}
      onTabIdsChange={(next) => {
        setTabIds(next);
        props.onTabIdsChange?.(next);
      }}
      collapsedSectionIds={collapsedSectionIds()}
      pinnedItems={pinnedItems()}
      peopleOrder={peopleOrder()}
      onPin={(item) => {
        setPinnedItems((current) =>
          current.some((candidate) => candidate.kind === item.kind && candidate.id === item.id)
            ? current
            : normalizeSidebarPinnedItems([...current, item]),
        );
        props.onPin(item);
      }}
      onUnpin={(item) => {
        setPinnedItems((current) =>
          current.filter((candidate) => candidate.kind !== item.kind || candidate.id !== item.id),
        );
        props.onUnpin(item);
      }}
      onReorderPinned={(items) => {
        setPinnedItems(items);
        props.onReorderPinned(items);
      }}
      onReorderPeople={(memberIds) => {
        setPeopleOrder(memberIds);
        props.onReorderPeople(memberIds);
      }}
      onMutateLayout={async (action) => {
        setLayout((current) => applySidebarLayoutAction(current, action));
        await props.onMutateLayout(action);
      }}
      onToggleSection={(sectionId) => {
        setCollapsedSectionIds((current) =>
          current.includes(sectionId)
            ? current.filter((candidate) => candidate !== sectionId)
            : [...current, sectionId],
        );
        props.onToggleSection(sectionId);
      }}
    />
  );
}

const meta = {
  title: "Navigation/Sidebar",
  component: Sidebar,
  render: (storyArgs) => <SettledArgs>{() => <InteractiveSidebar {...storyArgs} />}</SettledArgs>,
  args,
  parameters: { layout: "fullscreen" },
} satisfies Meta<typeof Sidebar>;

export default meta;
type Story = StoryObj<typeof meta>;

function withFooter(footer: () => JSX.Element): NonNullable<Story["render"]> {
  return (storyArgs) => <SettledArgs>{() => <InteractiveSidebar {...storyArgs} footer={footer()} />}</SettledArgs>;
}

export const Populated: Story = {
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const RecentActivity: Story = {
  args: { chatOrder: "recent", pinnedItems: pinnedOne },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const UnreadGroup: Story = {
  args: { chatOrder: "unread-group", pinnedItems: pinnedOne },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const UnreadFirst: Story = {
  args: { chatOrder: "unread-first", pinnedItems: pinnedOne },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const ServerUpdate: Story = {
  args: { serverName: "Research server", serverUpdate: { version: "0.24.0", running: false, onOpen: fn() } },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const ChatHistory: Story = {
  args: {
    chatHistory: {
      back: { name: "Research" },
      forward: null,
      keys: { back: "⌘[", forward: "⌘]" },
      onBack: fn(),
      onForward: fn(),
    },
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

const GB = 1024 ** 3;

export const StorageLow: Story = {
  render: withFooter(() => (
    <SidebarStorageCard
      level="low"
      serverName="Acme HQ"
      freeBytes={1.1 * GB}
      totalBytes={12 * GB}
      hostedPlan
      onFreeUpSpace={fn()}
      onDismiss={fn()}
    />
  )),
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const StorageFull: Story = {
  render: withFooter(() => (
    <SidebarStorageCard
      level="full"
      serverName="Acme HQ"
      freeBytes={0.14 * GB}
      totalBytes={12 * GB}
      hostedPlan
      onFreeUpSpace={fn()}
      onDismiss={fn()}
    />
  )),
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const StorageThisComputer: Story = {
  render: withFooter(() => (
    <SidebarStorageCard
      level="low"
      serverName="CodeBot"
      freeBytes={5_100_000_000}
      totalBytes={245_000_000_000}
      thisComputer
      onFreeUpSpace={fn()}
      onDismiss={fn()}
    />
  )),
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const MachineDiskAlert: Story = {
  render: withFooter(() => (
    <SidebarMachineCard
      serverName="Acme HQ"
      metric="disk"
      percent={87}
      level={80}
      freeBytes={9.6 * GB}
      recipientName="Alice Chen"
      critical={false}
      onOpenDetails={fn()}
      onDismiss={fn()}
    />
  )),
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const MachineMemoryCritical: Story = {
  render: withFooter(() => (
    <SidebarMachineCard
      serverName="Acme HQ"
      metric="memory"
      percent={97}
      level={85}
      freeBytes={0.4 * GB}
      recipientName="Alice Chen"
      critical
      onOpenDetails={fn()}
      onDismiss={fn()}
    />
  )),
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const PinnedOne: Story = {
  args: { pinnedItems: pinnedOne },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const PinnedTwo: Story = {
  args: { pinnedItems: pinnedTwo },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const PinnedFour: Story = {
  args: { agents: stressAgents, pinnedItems: pinnedFour },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const PinnedFive: Story = {
  args: { agents: stressAgents, pinnedItems: pinnedFive },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const PinnedSix: Story = {
  args: { agents: stressAgents, pinnedItems: pinnedSix },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const PinnedMany: Story = {
  args: {
    agents: stressAgents,
    pinnedItems: stressAgents.slice(0, 12).map((agent) => ({ kind: "agent", id: agent.id })),
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const PinnedLongLabels: Story = {
  args: { agents: longLabelAgents, pinnedItems: pinnedOne },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const AgentTiles: Story = {
  args: {
    people: [],
    directThreads: [],
    agentStates: {},
    agentMoods: {},
    pinnedItems: [],
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const UsageLimit: Story = {
  args: {
    agentStates: {
      chief: { kind: "limited", resetsAt: Math.floor(Date.now() / 1_000) + 70 * 60 },
      sales: { kind: "limited", resetsAt: null },
    },
    pinnedItems: [],
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const RunningSubagents: Story = {
  args: {
    agentStates: { chief: { kind: "working" }, research: { kind: "working" } },
    agentMoods: { chief: "working", research: "working" },
    agentSubagents: { chief: 14, research: 0 },
    pinnedItems: [],
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const BackgroundProcesses: Story = {
  args: {
    agentStates: { chief: { kind: "working" } },
    agentMoods: { chief: "working" },
    agentSubagents: { chief: 2 },
    agentProcesses: { chief: 3, research: 1 },
    pinnedItems: [],
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

function storyThread(id: string, title: string, minutes: number, status: ThreadItem["status"], unread = 0): ThreadItem {
  return {
    id,
    kind: "side",
    title,
    updatedAt: new Date(Date.now() - minutes * 60_000).toISOString(),
    status,
    unread,
  };
}

const storyThreads: Record<string, ThreadItem[]> = {
  chief: [
    storyThread("chief-launch", "Launch plan for the spring release", 2, { kind: "working" }),
    storyThread("chief-budget", "Q3 budget review", 18, { kind: "waiting", reason: "approval" }),
    storyThread("chief-hiring", "Hiring pipeline for two designers", 45, { kind: "idle" }, 2),
    storyThread("chief-board", "Board deck outline", 3 * 60, { kind: "idle" }),
    storyThread("chief-pricing", "Pricing page copy, second pass with the new plan names", 26 * 60, { kind: "idle" }),
    storyThread("chief-offsite", "Team offsite agenda", 3 * 24 * 60, { kind: "idle" }),
    storyThread("chief-vendors", "Vendor contracts that renew this year", 6 * 24 * 60, { kind: "failed" }),
    storyThread("chief-okr", "OKR draft", 9 * 24 * 60, { kind: "idle" }),
  ],
  research: [
    storyThread("research-market", "Market size of agent tools", 30, { kind: "idle" }),
    storyThread("research-survey", "User survey summary", 2 * 24 * 60, { kind: "idle" }),
  ],
};

function storyAgentThreads(): SidebarAgentThreads {
  return {
    threads: (agentId) => storyThreads[agentId] ?? [],
    openId: (agentId) => (agentId === "chief" ? "chief-board" : undefined),
    load: fn(),
    onOpen: fn(),
    onNew: fn(),
  };
}

export const AgentThreads: Story = {
  args: { agentThreads: storyAgentThreads(), pinnedItems: pinnedOne },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const AgentLongLabels: Story = {
  args: {
    agents: longLabelAgents,
    people: [],
    directThreads: [],
    agentStates: {},
    agentMoods: {},
    pinnedItems: [],
  },
  decorators: [
    (Story) => (
      <div
        style={{
          width: "240px",
          "min-width": "240px",
          "max-width": "400px",
          height: "100vh",
          overflow: "hidden",
          resize: "horizontal",
        }}
      >
        {Story()}
      </div>
    ),
  ],
};

export const TimestampLabels: Story = {
  ...AgentLongLabels,
  args: {
    ...AgentLongLabels.args,
    agents: longLabelAgents.map((agent, index) => {
      const updatedAt = new Date();
      const daysAgo = [0, 1, 30][index % 3];
      if (daysAgo === undefined) throw new Error("The timestamp story has no day offset.");
      updatedAt.setDate(updatedAt.getDate() - daysAgo);
      updatedAt.setHours(13, 42, 0, 0);
      return {
        ...agent,
        updatedAt: updatedAt.toISOString(),
        time: new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit" }).format(updatedAt),
      };
    }),
  },
};

export const AgentContextMenu: Story = {
  args: {
    people: [],
    directThreads: [],
    agentStates: {},
    agentMoods: {},
    layout: sectionedLayout,
    pinnedItems: [],
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const Sections: Story = {
  args: {
    layout: sectionedLayout,
    pinnedItems: pinnedOne,
    sectionDuplicateSupported: true,
    onDuplicateSection: fn(),
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

const folderIds = {
  clients: "55555555-5555-4555-8555-555555555550",
  acme: "55555555-5555-4555-8555-555555555551",
  launch: "55555555-5555-4555-8555-555555555552",
  northwind: "55555555-5555-4555-8555-555555555553",
  internal: "55555555-5555-4555-8555-555555555554",
  archive: "55555555-5555-4555-8555-555555555555",
};
const folderLayout: SidebarLayoutSnapshot = {
  revision: 1,
  sections: [
    { id: folderIds.clients, name: "Clients" },
    { id: folderIds.acme, name: "Acme Robotics", parentId: folderIds.clients },
    { id: folderIds.launch, name: "Launch", parentId: folderIds.acme },
    { id: folderIds.northwind, name: "Northwind", parentId: folderIds.clients },
    { id: folderIds.internal, name: "Internal" },
    { id: folderIds.archive, name: "Archive" },
  ],
  order: [
    "people",
    folderIds.clients,
    folderIds.acme,
    folderIds.launch,
    folderIds.northwind,
    folderIds.internal,
    folderIds.archive,
    "unassigned",
  ],
  agentAssignments: {
    chief: folderIds.internal,
    research: folderIds.acme,
    sales: folderIds.clients,
    "stress-agent-1": folderIds.acme,
    "stress-agent-2": folderIds.launch,
    "stress-agent-3": folderIds.launch,
    "stress-agent-4": folderIds.northwind,
    "stress-agent-5": folderIds.internal,
  },
  agentOrder: ["sales", "research", "stress-agent-1", "stress-agent-2", "stress-agent-3", "chief"],
};
const folderAgents = stressAgents.slice(0, 11);

export const Folders: Story = {
  args: {
    agents: folderAgents,
    layout: folderLayout,
    pinnedItems: [],
    foldersSupported: true,
    sectionDuplicateSupported: true,
    onDuplicateSection: fn(),
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const FoldersClosed: Story = {
  args: {
    agents: folderAgents,
    layout: folderLayout,
    pinnedItems: [],
    foldersSupported: true,
    collapsedSectionIds: [folderIds.acme, folderIds.internal],
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

const folderWorkArgs = {
  agents: folderAgents,
  layout: folderLayout,
  pinnedItems: [],
  foldersSupported: true,
};

export const FolderWorking: Story = {
  args: {
    ...folderWorkArgs,
    agentStates: { "stress-agent-1": { kind: "working" } },
    collapsedSectionIds: [folderIds.acme],
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const FolderWorkingNested: Story = {
  args: {
    ...folderWorkArgs,
    agentStates: {
      "stress-agent-3": { kind: "working" },
      "stress-agent-4": { kind: "routine", phase: "running", count: 1 },
      "stress-agent-5": { kind: "working" },
    },
    collapsedSectionIds: [folderIds.clients, folderIds.launch, folderIds.internal],
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const FolderWorkingInsideOpenFolder: Story = {
  args: {
    ...folderWorkArgs,
    agentStates: { "stress-agent-3": { kind: "working" } },
    collapsedSectionIds: [folderIds.launch],
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const FolderIdle: Story = {
  args: {
    ...folderWorkArgs,
    agentStates: { research: { kind: "unread", count: 3 }, "stress-agent-3": { kind: "responded" } },
    collapsedSectionIds: [folderIds.clients, folderIds.internal],
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const FolderWorkingReducedMotion: Story = {
  ...FolderWorkingNested,
  parameters: { chromatic: { prefersReducedMotion: "reduce" } },
};

const rowSizeStates: Record<string, SidebarAgentState> = {
  chief: { kind: "working" },
  research: { kind: "unread", count: 3 },
  sales: { kind: "working" },
  "stress-agent-3": { kind: "working" },
};
const rowSizeMoods: Record<string, AvatarMood> = { chief: "working", sales: "working", "stress-agent-3": "working" };
const rowSizeArgs = {
  ...folderWorkArgs,
  agentStates: rowSizeStates,
  agentMoods: rowSizeMoods,
  agentSubagents: { chief: 2 },
  agentProcesses: { sales: 1 },
  channels: storyChannels.slice(1, 3),
  onSelectChannel: fn(),
  collapsedSectionIds: [folderIds.launch],
};

export const RowSizeLarge: Story = {
  args: { ...rowSizeArgs, rowSize: "large" },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const RowSizeMedium: Story = {
  args: { ...rowSizeArgs, rowSize: "medium" },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const RowSizeSmall: Story = {
  args: { ...rowSizeArgs, rowSize: "small" },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const RowSizeSmallCompact: Story = {
  args: { ...rowSizeArgs, rowSize: "small", compact: true },
  decorators: [(Story) => <div style={{ width: "80px", height: "100vh" }}>{Story()}</div>],
};

export const FolderTabs: Story = {
  args: {
    agents: folderAgents,
    layout: folderLayout,
    pinnedItems: [],
    foldersSupported: true,
    tabIds: ["unread", `folder:${folderIds.clients}`, `folder:${folderIds.internal}`, `folder:${folderIds.archive}`],
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const DragStress: Story = {
  args: { agents: stressAgents, layout: stressLayout, pinnedItems: pinnedSix },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const ArchivedAgentOpen: Story = {
  args: {
    agents: stressAgents,
    layout: stressLayout,
    pinnedItems: [],
    activeAgentId: "stress-agent-2",
    archivedPeekAgentId: "stress-agent-2",
    onUnarchiveAgent: fn(),
    onArchiveAgent: fn(),
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const SectionsCollapsed: Story = {
  args: { layout: sectionedLayout, collapsedSectionIds: [demoSectionId], pinnedItems: [] },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const HiddenAgents: Story = {
  args: { layout: sectionedLayout, pinnedItems: [], userHiddenAgents, onHideAgent: fn(), onRestoreAgent: fn() },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const HiddenAgentsOpen: Story = {
  args: {
    layout: sectionedLayout,
    pinnedItems: [],
    collapsedSectionIds: [SIDEBAR_HIDDEN_GROUP_OPEN_ID],
    userHiddenAgents,
    onHideAgent: fn(),
    onRestoreAgent: fn(),
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const SectionLongLabels: Story = {
  args: { layout: longSectionLayout, people: [], directThreads: [], pinnedItems: [] },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const SectionRename: Story = {
  args: { layout: sectionedLayout, pinnedItems: [] },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const Compact: Story = {
  args: { compact: true },
};

export const LongServerName: Story = {
  args: { serverName: "Synthetify production workspace with a long name" },
  decorators: [(Story) => <div style={{ width: "240px", height: "100vh" }}>{Story()}</div>],
};

const serverMenu = {
  servers: STORY_SERVERS,
  onViewChange: fn(),
  onSelect: fn(),
  onAdd: fn(),
  onSetMuted: fn(),
  onOpenNotificationSettings: fn(),
  onOpenSettings: fn(),
};

export const ServerMenuRailView: Story = {
  args: { serverMenu: { ...serverMenu, view: "rail" } },
};

export const ServerMenuMenuView: Story = {
  args: { serverMenu: { ...serverMenu, view: "menu" } },
};

export const EmptyPinDropTarget: Story = {
  args: {
    people: [],
    directThreads: [],
    pinnedItems: [],
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

const dragOffsetAgents = stressAgents.slice(0, 6);
const dragOffsetLayout: SidebarLayoutSnapshot = {
  revision: 1,
  sections: [
    { id: demoSectionId, name: "Core team" },
    { id: emptySectionId, name: "Empty section" },
  ],
  order: ["people", demoSectionId, emptySectionId, "unassigned"],
  agentAssignments: {
    "stress-agent-1": demoSectionId,
    "stress-agent-2": demoSectionId,
    "stress-agent-3": demoSectionId,
  },
  agentOrder: dragOffsetAgents.map((agent) => agent.id),
};

export const DragOffsets: Story = {
  args: { agents: dragOffsetAgents, layout: dragOffsetLayout, pinnedItems: pinnedThree },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const Empty: Story = {
  args: {
    agents: [],
    people: [],
    directThreads: [],
    agentStates: {},
    agentMoods: {},
    pinnedItems: [],
  },
};

export const FirstAgent: Story = {
  args: {
    ...Empty.args,
    emptyAction: {
      label: "Create your first agent",
      avatarSeed: "first-bot",
      onSelect: fn(),
    },
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const EmptySections: Story = {
  args: {
    ...FirstAgent.args,
    layout: {
      ...defaultSidebarLayout(),
      sections: [
        { id: demoSectionId, name: "Product" },
        { id: emptySectionId, name: "Research" },
      ],
      order: ["people", "unassigned", demoSectionId, emptySectionId],
    },
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const FirstAgentNarrow: Story = {
  ...FirstAgent,
  decorators: [(Story) => <div style={{ width: "220px", height: "100vh" }}>{Story()}</div>],
};

export const FirstAgentCompact: Story = {
  args: { ...FirstAgent.args, compact: true },
  decorators: [(Story) => <div style={{ width: "80px", height: "100vh" }}>{Story()}</div>],
};

export const Channels: Story = {
  args: {
    agents: stressAgents,
    channels: storyChannels,
    activeChannelId: "channel-3",
    onSelectChannel: fn(),
    onEditChannel: fn(),
    onDeleteChannel: fn(async () => undefined),
    pinnedItems: [
      { kind: "channel", id: "channel-4" },
      { kind: "agent", id: "chief" },
    ],
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const ChannelsWaiting: Story = {
  args: {
    ...Channels.args,
    agentStates: { ...agentStates, research: { kind: "waiting", reason: "question", detail: "Which quarter?" } },
    channelWaits: {
      "channel-2": { kind: "waiting", reason: "takeover", detail: null },
      "channel-4": { kind: "waiting", reason: "approval", detail: "git push origin main" },
    },
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const ChannelsCompact: Story = {
  args: { ...Channels.args, compact: true },
};

export const ChannelContextMenu: Story = {
  args: { ...Channels.args, pinnedItems: [] },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const DeletedChats: Story = {
  args: {
    ...Channels.args,
    showingArchivedChannels: true,
    deletedChannels: storyChannels.map((channel) => ({ ...channel, id: `deleted-${channel.id}`, archived: true })),
  },
};

const feltBadgeStates: Record<string, SidebarAgentState> = {
  chief: { kind: "unread", count: 1 },
  research: { kind: "unread", count: 10 },
  sales: { kind: "unread", count: 128 },
  "stress-agent-1": { kind: "routine", phase: "failed", count: 1 },
};

export const FeltBadges: Story = {
  args: {
    ...Channels.args,
    activeAgentId: "research",
    activeChannelId: null,
    agentStates: feltBadgeStates,
    pinnedItems: [
      { kind: "agent", id: "research" },
      { kind: "agent", id: "stress-agent-1" },
      { kind: "channel", id: "channel-13" },
      { kind: "channel", id: "channel-2" },
    ],
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

const feltBadgeSteps: {
  label: string;
  chief?: SidebarAgentState | undefined;
  sales?: SidebarAgentState | undefined;
}[] = [
  { label: "1", chief: { kind: "unread", count: 1 } },
  { label: "10", chief: { kind: "unread", count: 10 } },
  { label: "128", chief: { kind: "unread", count: 128 } },
  { label: "Read", chief: undefined },
  { label: "Fail", sales: { kind: "routine", phase: "failed", count: 1 } },
  { label: "Succeed", sales: undefined },
];

function FeltBadgeTransitions(props: Parameters<typeof Sidebar>[0]) {
  const [states, setStates] = createSignal<Record<string, SidebarAgentState>>({});
  const apply = (step: (typeof feltBadgeSteps)[number]) =>
    setStates((current) => {
      const next = { ...current };
      for (const id of ["chief", "sales"] as const) {
        if (!(id in step)) continue;
        const state = step[id];
        if (state) next[id] = state;
        else delete next[id];
      }
      return next;
    });
  return (
    <div class="grid h-screen w-[280px] grid-rows-[auto_1fr]">
      <div class="flex flex-wrap gap-1 p-2">
        <For each={feltBadgeSteps}>
          {(step) => (
            <Button size="sm" variant="outline" onClick={() => apply(step)}>
              {step.label}
            </Button>
          )}
        </For>
      </div>
      <InteractiveSidebar {...props} agentStates={states()} />
    </div>
  );
}

export const FeltBadgeMotion: Story = {
  args: { pinnedItems: [{ kind: "agent", id: "chief" }], activeAgentId: "research" },
  render: (storyArgs) => <SettledArgs>{() => <FeltBadgeTransitions {...storyArgs} />}</SettledArgs>,
};

const [storyLocalServer] = STORY_SERVERS;
if (!storyLocalServer) throw new Error("Story server fixtures need a local server.");

function guestServer(id: string, name: string, patch: Partial<typeof storyLocalServer> = {}): typeof storyLocalServer {
  return {
    ...storyLocalServer,
    id,
    name: `Chat: ${name}`,
    kind: "remote",
    role: "member",
    active: false,
    thisComputer: undefined,
    compatibility: null,
    ...patch,
  };
}

interface StoryGuest {
  id: string;
  name: string;
  host: string;
  unreadCount?: number;
  patch?: Partial<typeof storyLocalServer>;
}

const storyGuests: StoryGuest[] = [
  { id: "guest-sprint", name: "Sprint Planning", host: "Mehmet" },
  { id: "guest-lisbon", name: "Lisbon Trip 2027", host: "Aylin", unreadCount: 2 },
  {
    id: "guest-long",
    name: "Quarterly budget review with the whole finance group",
    host: "Mehmet Yildirim-Schneider",
  },
  { id: "guest-weekend", name: "Weekend trip", host: "Alice Chen" },
  { id: "guest-launch", name: "Product launch review", host: "Alexandra Montgomery-Whitfield" },
  { id: "guest-garage", name: "Garage Band", host: "Aylin", patch: { notificationsMuted: true } },
  { id: "guest-book", name: "Book Club", host: "Deniz", patch: { state: "offline" } },
];
const guestProfiles = [
  { memberId: "yusuf", name: "Yusuf" },
  { memberId: "kaan", name: "Kaan" },
];
const guestPeople = guestProfiles.map(({ memberId }) => ({ memberId, since: "start" as const }));
const guestChats = new Map(
  storyGuests.map(({ id, name, host, patch }) => [
    id,
    {
      server: guestServer(id, name, patch),
      host: { memberId: `host-${host}`, name: host },
      logoId: id,
      people: guestPeople,
      profiles: guestProfiles,
      listed: true,
      offline: patch?.state === "offline",
    },
  ]),
);
const guestChannels = storyGuests.map(
  ({ id, name, unreadCount = 0 }): ChannelSummary => ({
    id,
    name,
    title: "",
    instructions: "",
    members: [],
    leadAgentId: null,
    archived: false,
    revision: 1,
    createdAt: new Date(Date.now() - 86_400_000).toISOString(),
    unreadCount,
    activeTasks: 0,
    lastMessage: null,
    people: guestPeople,
  }),
);
const guestFolderArgs = {
  ...folderWorkArgs,
  guestChats,
  channels: guestChannels,
  topChatIds: new Set(["guest-sprint", "guest-weekend", "guest-launch"]),
  onSelectChannel: fn(),
  layout: {
    ...folderLayout,
    agentAssignments: {
      ...folderLayout.agentAssignments,
      "guest-lisbon": folderIds.internal,
      "guest-long": folderIds.clients,
      "guest-garage": folderIds.clients,
      "guest-weekend": folderIds.internal,
      "guest-launch": folderIds.internal,
      "guest-book": folderIds.internal,
    },
  },
};

const invitation: SidebarInvitation = {
  inviteId: "invite-design-review",
  chatName: "Design Review",
  hostName: "Mehmet",
  hostAvatarUrl: null,
  pending: null,
  error: null,
};

export const InvitedChats: Story = {
  args: { ...guestFolderArgs, activeAgentId: "", activeChannelId: "guest-garage" },
  decorators: [(Story) => <div style={{ width: "300px", height: "100vh" }}>{Story()}</div>],
};

export const InvitedChatsNarrow: Story = {
  args: { ...guestFolderArgs, compact: true },
  decorators: [(Story) => <div style={{ width: "72px", height: "100vh" }}>{Story()}</div>],
};

export const InvitationCard: Story = {
  args: { ...guestFolderArgs, invitations: [invitation], onAcceptInvitation: fn(), onDeclineInvitation: fn() },
  decorators: [(Story) => <div style={{ width: "300px", height: "100vh" }}>{Story()}</div>],
};

/** An invitation to a whole server says so, with the role that the owner chose. */
export const InvitationCardServer: Story = {
  args: {
    ...guestFolderArgs,
    invitations: [
      {
        ...invitation,
        kind: "server",
        role: "admin",
        inviteId: "invite-studio",
        chatName: "Studio",
        hostName: "Mehmet",
      },
      {
        ...invitation,
        kind: "server",
        role: "member",
        inviteId: "invite-lab",
        chatName: "Research lab",
        hostName: "Aylin Demir",
      },
      invitation,
    ],
    onAcceptInvitation: fn(),
    onDeclineInvitation: fn(),
  },
  decorators: [(Story) => <div style={{ width: "300px", height: "100vh" }}>{Story()}</div>],
};

export const InvitationCardBusy: Story = {
  args: {
    ...guestFolderArgs,
    invitations: [
      { ...invitation, pending: "accept" },
      {
        ...invitation,
        inviteId: "invite-failed",
        chatName: "Pitch Deck Crew",
        error: "The invitation could not be accepted. Try again.",
      },
    ],
  },
  decorators: [(Story) => <div style={{ width: "300px", height: "100vh" }}>{Story()}</div>],
};

const invitationNames = [
  ["Design Review", "Mehmet"],
  ["Pitch Deck Crew", "Aylin Demir"],
  ["Weekend trip", "Alice Chen"],
  ["Lisbon Trip 2027", "Deniz"],
  ["Book Club", "Kaan"],
];

function invitationList(count: number): SidebarInvitation[] {
  return invitationNames.slice(0, count).map(([chatName, hostName], index) => ({
    inviteId: `invite-${index}`,
    chatName: chatName ?? "",
    hostName: hostName ?? "",
    hostAvatarUrl: null,
    pending: null,
    error: null,
  }));
}

const invitationWidth = [
  (Story: () => JSX.Element) => <div style={{ width: "300px", height: "100vh" }}>{Story()}</div>,
];
const invitationHandlers = { onAcceptInvitation: fn(), onDeclineInvitation: fn(), onBlockInvitationSender: fn() };

export const InvitationsTwo: Story = {
  args: { ...guestFolderArgs, invitations: invitationList(2), ...invitationHandlers },
  decorators: invitationWidth,
};

export const InvitationsFive: Story = {
  args: {
    ...guestFolderArgs,
    invitations: invitationList(2),
    invitationMore: { count: 3, expanded: false, onToggle: fn() },
    ...invitationHandlers,
  },
  decorators: invitationWidth,
};

export const InvitationsFiveOpen: Story = {
  args: {
    ...guestFolderArgs,
    invitations: invitationList(5),
    invitationMore: { count: 3, expanded: true, onToggle: fn() },
    ...invitationHandlers,
  },
  decorators: invitationWidth,
};

export const InvitationsThree: Story = {
  args: {
    ...guestFolderArgs,
    invitations: invitationList(2),
    invitationMore: { count: 1, expanded: false, onToggle: fn() },
    ...invitationHandlers,
  },
  decorators: invitationWidth,
};

export const InvitationLongNames: Story = {
  args: {
    ...guestFolderArgs,
    invitations: [
      {
        ...invitation,
        chatName: "Quarterly budget review with the whole finance group and the auditors",
        hostName: "Alexandra Montgomery-Whitfield the Third",
      },
      { ...invitation, inviteId: "invite-rtl", chatName: "مراجعة التصميم", hostName: "ليلى" },
    ],
    ...invitationHandlers,
  },
  decorators: invitationWidth,
};

export const InvitationNoName: Story = {
  args: {
    ...guestFolderArgs,
    invitations: [{ ...invitation, hostName: "Somebody" }],
    ...invitationHandlers,
  },
  decorators: invitationWidth,
};

export const InvitationDeclined: Story = {
  args: {
    ...guestFolderArgs,
    invitations: invitationList(1),
    invitationNotice: { kind: "declined", name: "Ada", pending: false, error: null },
    ...invitationHandlers,
  },
  decorators: invitationWidth,
};

export const InvitationBlockFailed: Story = {
  args: {
    ...guestFolderArgs,
    invitationNotice: { kind: "declined", name: "Ada", pending: false, error: "Ada could not be blocked. Try again." },
    ...invitationHandlers,
  },
  decorators: invitationWidth,
};

export const InvitationBlocked: Story = {
  args: {
    ...guestFolderArgs,
    invitationNotice: { kind: "blocked", name: "Ada", pending: false, error: null },
    ...invitationHandlers,
  },
  decorators: invitationWidth,
};

export const InvitationTakenBack: Story = {
  args: {
    ...guestFolderArgs,
    invitations: invitationList(1),
    invitationNotice: { kind: "takenBack", name: "Ada", pending: false, error: null },
    ...invitationHandlers,
  },
  decorators: invitationWidth,
};

export const InvitationCardNarrow: Story = {
  args: {
    ...guestFolderArgs,
    compact: true,
    invitations: invitationList(2),
    invitationMore: { count: 3, expanded: false, onToggle: fn() },
    ...invitationHandlers,
  },
  decorators: [(Story) => <div style={{ width: "72px", height: "100vh" }}>{Story()}</div>],
};

export const InvitedChatsLongHost: Story = {
  args: { ...guestFolderArgs, activeAgentId: "", activeChannelId: "guest-weekend" },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const InvitedChatsLongHostNarrow: Story = {
  args: { ...guestFolderArgs, activeAgentId: "", activeChannelId: "guest-weekend" },
  decorators: [(Story) => <div style={{ width: "210px", height: "100vh" }}>{Story()}</div>],
};

function incoming(index: number) {
  const [chatName, name] = invitationNames[index] ?? ["", ""];
  return {
    inviteId: `invite-${index}`,
    hostId: `host-${index}`,
    chatName: chatName ?? "",
    from: { userId: `user-${index}`, name: index === 3 ? null : (name ?? null), avatarUrl: null },
    createdAt: 1_000 - index,
    expiresAt: 10_000_000,
  };
}

function ConnectedInvitations(props: { base: Parameters<typeof Sidebar>[0]; acceptMs: number; failAccept: boolean }) {
  let list = [0, 1, 2, 3, 4].map(incoming);
  const store = createInvitationsStore({
    port: {
      list: async () => ({ supported: true, invitations: list }),
      seen: async () => undefined,
      accept: async ({ inviteId }) => {
        await new Promise((resolve) => setTimeout(resolve, props.acceptMs));
        if (props.failAccept) throw new Error("network");
        list = list.filter((item) => item.inviteId !== inviteId);
        return { serverId: `server-${inviteId}` };
      },
      decline: async ({ inviteId }) => {
        list = list.filter((item) => item.inviteId !== inviteId);
      },
    },
    openChat: fn(),
    errorText: (_error, kind) => (kind === "accept" ? "The invitation could not be accepted. Try again." : "Failed."),
  });
  const [snapshot, setSnapshot] = createSignal(store.snapshot());
  const [expanded, setExpanded] = createSignal(false);
  store.subscribe(() => setSnapshot(store.snapshot()));
  void store.refresh();
  return (
    <div style={{ width: "300px", height: "100vh" }}>
      <InteractiveSidebar
        {...props.base}
        invitations={toSidebarInvitations(snapshot(), "Somebody", expanded() ? 99 : 2)}
        invitationMore={
          snapshot().invitations.length > 2
            ? {
                count: snapshot().invitations.length - 2,
                expanded: expanded(),
                onToggle: () => setExpanded(!expanded()),
              }
            : undefined
        }
        invitationNotice={
          snapshot().notice
            ? {
                kind: snapshot().notice?.kind ?? "declined",
                name: snapshot().notice?.name ?? "Somebody",
                pending: snapshot().notice?.pending ?? false,
                error: snapshot().notice?.error ?? null,
              }
            : undefined
        }
        onAcceptInvitation={(id) => void store.accept(id)}
        onDeclineInvitation={(id) => void store.decline(id)}
        onBlockInvitationSender={() => void store.block()}
        onDismissInvitationNotice={() => store.dismissNotice()}
      />
    </div>
  );
}

export const InvitationsConnected: Story = {
  args: guestFolderArgs,
  render: (storyArgs) => (
    <SettledArgs>{() => <ConnectedInvitations base={storyArgs} acceptMs={400} failAccept={false} />}</SettledArgs>
  ),
};

export const InvitationsConnectedSlowAccept: Story = {
  args: guestFolderArgs,
  render: (storyArgs) => (
    <SettledArgs>{() => <ConnectedInvitations base={storyArgs} acceptMs={600_000} failAccept={false} />}</SettledArgs>
  ),
};

export const InvitationsConnectedAcceptFails: Story = {
  args: guestFolderArgs,
  render: (storyArgs) => (
    <SettledArgs>{() => <ConnectedInvitations base={storyArgs} acceptMs={300} failAccept={true} />}</SettledArgs>
  ),
};

/** Two chats are muted: a crossed bell shows at the row and the unread count is gray. */
export const MutedChats: Story = {
  args: {
    ...rowSizeArgs,
    rowSize: "large",
    mutedAgentIds: new Set(["research", "channel-2"]),
    agentStates: {
      ...rowSizeStates,
      research: { kind: "unread", count: 3, muted: true },
      sales: { kind: "unread", count: 2 },
    },
    channels: storyChannels
      .slice(1, 3)
      .map((channel) => ({ ...channel, unreadCount: channel.id === "channel-2" ? 4 : 1 })),
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};

export const FolderUnreadTab: Story = {
  args: {
    ...folderWorkArgs,
    tabIds: ["unread"],
    agentStates: { "stress-agent-2": { kind: "unread", count: 1 } },
    people: [],
  },
  decorators: [(Story) => <div style={{ width: "280px", height: "100vh" }}>{Story()}</div>],
};
