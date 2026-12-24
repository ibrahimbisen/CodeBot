import type { ChannelDraft } from "@codebot/contracts/ipc";
import {
  NO_VISITING_AGENTS,
  type VisitingAgent,
  type VisitingAgents,
  type VisitingAgentsInput,
} from "@codebot/contracts/visiting-agents";
import { SettingsPanel, SettingsPanelContent, SettingsPanelHeader } from "@codebot/ui/components/SettingsPanel";
import type { AgentProfile } from "@codebot/ui/data";
import { createSignal, createStore } from "solid-js";
import { fn } from "storybook/test";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { lookProfile } from "../src/features/channels/agent-look-profile";
import { ChannelEditor } from "../src/features/channels/ChannelEditor";
import { ChannelsControllerProvider } from "../src/features/channels/channels-context";
import type { ChannelsController } from "../src/features/channels/channels-controller";
import { ChatMuteProvider } from "../src/features/channels/chat-mute-context";
import { EVERY_STATE, type SeedInvitation } from "./add-people-scenarios";
import { requireFixture, STORY_AGENTS } from "./fixtures";

interface Scenario {
  name: string;
  title: string;
  instructions: string;
  agents: string[];
  people: { id: string; name: string; guest?: boolean }[];
  invites: SeedInvitation[];
  owner: boolean;
  mayAskAgents?: boolean;
  visiting?: VisitingAgents;
  width: number;
}

const NAMES = ["Hexis Company Builder", "SIBR Proposal expert", "Market Researcher", "Code Reviewer"];
const LONG_AGENTS = [
  "Senior Regulatory Compliance Analyst for Europe",
  "Quarterly Revenue Forecasting Specialist",
  "Customer Success Operations Lead",
  "Legal Review Assistant",
  "Data Warehouse Engineer",
  "Release Notes Writer",
  "Support Triage Agent",
  "Market Researcher",
];

function agentsFor(names: string[]): AgentProfile[] {
  return names.map((name, index) => ({
    ...requireFixture(STORY_AGENTS[index % STORY_AGENTS.length], "Story agent"),
    id: `story-agent-${index}`,
    name,
  }));
}

function fakeController(scenario: Scenario): ChannelsController {
  const agents = agentsFor(scenario.agents);
  const self = "member-self";
  const [state, setState] = createStore({
    page: {
      messages: [],
      channel: {
        id: "chat-1",
        name: scenario.name,
        title: scenario.title,
        instructions: scenario.instructions,
        revision: 1,
        archived: false,
        createdAt: "2026-12-01T10:00:00Z",
        leadAgentId: agents[0]?.id ?? null,
        members: agents.map((agent) => ({ agentId: agent.id })),
        people: scenario.people.length ? [{ memberId: self }, ...scenario.people.map((p) => ({ memberId: p.id }))] : [],
        ...(scenario.people.length ? { talk: "people" as const, agentsAnswer: "auto" as const } : {}),
        browser: { kind: "members" },
        isolated: true,
        icon: { name: "briefcase", hue: "blue" },
      },
    },
  });
  const [visiting, setVisiting] = createStore({ chat: scenario.visiting ?? structuredClone(NO_VISITING_AGENTS) });
  const people = [
    { memberId: self, name: "You" },
    ...scenario.people.map((person) => ({ memberId: person.id, name: person.name })),
  ];
  const controller = {
    state,
    agents: () => [
      ...agents,
      ...agentsFor([...scenario.agents, "Spare Helper"])
        .slice(-1)
        .map((agent) => ({ ...agent, id: "story-spare" })),
    ],
    people: () => people,
    selfMemberId: () => self,
    canManagePeople: () => scenario.owner,
    groupChatSupported: () => true,
    browserSupported: () => true,
    isolationSupported: () => true,
    pictureSupported: () => true,
    contextActionsSupported: () => true,
    historyDeletionSupported: () => scenario.owner,
    compactAvailable: async () => true,
    clearContext: async () => {},
    compactContext: async () => {},
    deleteHistory: async () => {},
    setImage: async () => {},
    refresh: async () => {},
    setPeople: async () => ({ ok: true }),
    typingMemberIds: () => [],
    command: async (command: { type: string; draft?: ChannelDraft }) => {
      if (command.type === "save" && command.draft) {
        setState((draft) => {
          Object.assign(draft.page.channel, command.draft);
        });
      }
      return true;
    },
    visiting: {
      supported: () => scenario.visiting !== undefined,
      tooOld: () => false,
      loaded: () => true,
      of: () => visiting.chat,
      profile: (_channel: string, id: string, name?: string) => {
        const agent = visiting.chat.agents.find((item) => item.agentId === id);
        return lookProfile(id, name ?? agent?.name ?? "", agent?.look);
      },
      load: async () => {},
      ownAgents: async () => [
        { id: "nova", name: "Nova", canVisit: true },
        { id: "milo", name: "Milo", canVisit: true },
      ],
      act: async (input: VisitingAgentsInput) => {
        if (input.action === "trust")
          setVisiting((draft) => {
            draft.chat.trusted = input.mayBring
              ? [...draft.chat.trusted, input.memberId]
              : draft.chat.trusted.filter((memberId) => memberId !== input.memberId);
          });
        return { ok: true };
      },
    },
    invites: {
      supported: () => scenario.owner,
      load: async () => ({ ok: true }),
      list: () =>
        scenario.invites.map((invite, index) => ({
          inviteId: `invite-${index}`,
          ...invite,
          stateAt: Date.now() - invite.ageMs,
          expired: invite.state === "expired",
          expiresAt: "2026-12-20T10:00:00Z",
          showEarlier: false,
        })),
      guests: () => scenario.people.filter((p) => p.guest).map((p) => ({ memberId: p.id, name: p.name })),
      access: () => ({
        mayAskAgents: scenario.mayAskAgents === true,
        canManage: scenario.owner,
        canSetAgents: scenario.owner,
      }),
      mode: () => "new",
      link: () => (scenario.invites.length ? "https://example.test/invite" : null),
      setAgents: async () => ({ ok: true }),
      removeGuest: async () => ({ ok: true }),
      cancel: async () => ({ ok: true }),
      add: async () => [],
    },
  };
  // biome-ignore lint/nursery/noUnsafeTypeAssertion: the story fakes only the parts of the controller that the page reads
  return controller as unknown as ChannelsController;
}

function Page(props: { scenario: Scenario; muted?: boolean }) {
  const controller = fakeController(props.scenario);
  const [muted, setMuted] = createSignal(props.muted === true);
  return (
    <ChatMuteProvider value={{ supported: () => true, muted: () => muted(), setMuted: (_chatId, on) => setMuted(on) }}>
      <PageBody scenario={props.scenario} controller={controller} />
    </ChatMuteProvider>
  );
}

function PageBody(props: { scenario: Scenario; controller: ChannelsController }) {
  const controller = props.controller;
  return (
    <main
      class="conversation-panel agent-memories-story-stage"
      style={`--settings-panel-width: ${props.scenario.width}px`}
    >
      <ChannelsControllerProvider controller={controller}>
        <SettingsPanel
          id="channel-side-panel"
          label="Group chat panel"
          width={props.scenario.width}
          maxWidth={700}
          onResize={fn()}
          onResizeEnd={fn()}
        >
          <SettingsPanelHeader title="Group chat settings" onClose={fn()} closeLabel="Close group chat panel" />
          <SettingsPanelContent>
            <ChannelEditor
              memoryCount={0}
              routineCount={0}
              onOpenMemories={fn()}
              onOpenRoutines={fn()}
              onOpenFolders={fn()}
              onSearch={fn()}
            />
          </SettingsPanelContent>
        </SettingsPanel>
      </ChannelsControllerProvider>
    </main>
  );
}

const mine: Scenario = {
  name: "Hexis Group Chat Gang",
  title: "",
  instructions: "We will discuss things to do for Hexis",
  agents: NAMES,
  people: [],
  invites: [],
  owner: true,
  width: 340,
};
const team: Scenario = {
  name: "Launch Crew",
  title: "Plan and ship the spring launch",
  instructions: "Keep answers short and cite the plan.",
  agents: ["Launch Planner", "Copy Editor"],
  people: [
    { id: "p1", name: "Daniel Okafor", guest: true },
    { id: "p2", name: "Priya Nair", guest: true },
  ],
  invites: [
    { email: "lena.fischer@example.com", name: null, userId: null, state: "sent", ageMs: 60_000, delivery: "link" },
  ],
  owner: true,
  width: 340,
};
const NOVA: VisitingAgent = {
  agentId: "visiting:nova",
  name: "Nova",
  ownerMemberId: "p1",
  ownerName: "Daniel Okafor",
  state: "offline",
  waiting: 1,
};
const trusting: Scenario = {
  ...team,
  invites: [],
  visiting: { mayBring: false, canTrust: true, trusted: ["p1"], agents: [NOVA] },
};
const bringing: Scenario = {
  ...team,
  invites: [],
  owner: false,
  visiting: {
    mayBring: true,
    canTrust: false,
    trusted: [],
    agents: [
      NOVA,
      {
        ...NOVA,
        agentId: "visiting:milo",
        name: "Milo",
        ownerMemberId: "member-self",
        state: "ready",
        waiting: 0,
        mine: {
          localAgentId: "milo",
          brief: "I am free on Saturday after 14:00.",
          dailyLimit: 40,
          usedToday: 12,
          paused: false,
        },
      },
    ],
  },
};
const twelve: Scenario = {
  name: "Customer Success Operations Quarterly Planning — Europe & Middle East",
  title: "Quarterly planning for all regions, with the finance and legal review steps",
  instructions: "Always answer in the language of the question.",
  agents: LONG_AGENTS,
  people: [
    { id: "p1", name: "Alexandra Konstantinopoulou-Papadimitriou", guest: true },
    { id: "p2", name: "Mohammed Al-Rashid Abdulaziz Al-Saud", guest: true },
    { id: "p3", name: "Sam Lee" },
  ],
  invites: [
    {
      email: "priyanka.venkataraman@longcompanyname.example.com",
      name: null,
      userId: null,
      state: "expired",
      ageMs: 31 * 86_400_000,
      delivery: "link",
    },
  ],
  owner: true,
  mayAskAgents: true,
  width: 340,
};
const member: Scenario = {
  ...team,
  invites: [],
  people: [
    { id: "p1", name: "Maya Chen" },
    { id: "p2", name: "Daniel Okafor" },
  ],
  owner: false,
  mayAskAgents: true,
};

const meta = {
  title: "Settings/Group Chat Settings Page",
  parameters: { layout: "fullscreen" },
} satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;

export const OnlyYou: Story = { render: () => <Page scenario={mine} /> };
export const OnlyYouWide: Story = { render: () => <Page scenario={{ ...mine, width: 560 }} /> };
export const ThreePeople: Story = { render: () => <Page scenario={team} /> };
export const ThreePeopleWide: Story = { render: () => <Page scenario={{ ...team, width: 560 }} /> };
export const Twelve: Story = { render: () => <Page scenario={twelve} /> };
export const TwelveWide: Story = { render: () => <Page scenario={{ ...twelve, width: 560 }} /> };
export const NotOwner: Story = { render: () => <Page scenario={member} /> };
export const NotOwnerWide: Story = { render: () => <Page scenario={{ ...member, width: 560 }} /> };
export const EveryInvitation: Story = { render: () => <Page scenario={{ ...team, invites: EVERY_STATE }} /> };
export const EveryInvitationWide: Story = {
  render: () => <Page scenario={{ ...team, invites: EVERY_STATE, width: 560 }} />,
};
export const PeopleWithAgents: Story = { render: () => <Page scenario={trusting} /> };
export const PeopleWithAgentsWide: Story = { render: () => <Page scenario={{ ...trusting, width: 560 }} /> };
export const BringMyAgent: Story = { render: () => <Page scenario={{ ...bringing, width: 420 }} /> };
export const MuteButton: Story = { render: () => <Page scenario={team} /> };
export const Muted: Story = { render: () => <Page scenario={team} muted /> };
