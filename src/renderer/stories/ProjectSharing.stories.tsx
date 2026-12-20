import type { Meta, StoryObj } from "storybook-solidjs-vite";
import type { MockProjectSeed, MockSharingSeed } from "../src/preview/mock-projects";
import {
  manyPeople,
  offlineServers,
  oldServers,
  ownerProject,
  SHARE_AGENTS,
  SHARE_PEOPLE,
  SHARED_LIST,
  SharingStory,
  type StoryStep,
  sharingPlay,
  storyChats,
} from "./project-sharing-story";

const meta = {
  title: "Projects/Sharing/Owner",
  parameters: { layout: "fullscreen" },
} satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

const NAME = "Web shop";
const OPEN: StoryStep[] = ["settings", "people"];
const AGENT_IDS = SHARE_AGENTS.map((agent) => agent.id);

function story(
  sharing: MockSharingSeed,
  steps: StoryStep[],
  extra: {
    project?: Partial<MockProjectSeed>;
    people?: typeof SHARE_PEOPLE;
    members?: "loading" | "error";
    offline?: boolean;
  } = {},
): Story {
  return {
    render: () => (
      <SharingStory
        projects={[ownerProject(sharing, extra.project)]}
        {...(extra.people ? { people: extra.people } : {})}
        {...(extra.members ? { members: extra.members } : {})}
        {...(extra.offline ? { options: { servers: offlineServers() } } : {})}
      />
    ),
    play: sharingPlay(NAME, steps),
  };
}

const manyMembers = (count: number) =>
  Array.from({ length: count }, (_, index) => ({
    memberId: `member-bulk-${index}`,
    level: "view" as const,
    chats: { all: true as const },
  }));

export const PeopleList = story(SHARED_LIST, OPEN);
export const PeopleEmpty = story({}, OPEN);
export const PeopleLoading = story({ failure: "loading" }, OPEN);
export const PeopleReadError = story({ failure: "read" }, OPEN);
export const PeopleDamaged = story({ damaged: true }, OPEN);
export const PeopleOffline = story(SHARED_LIST, OPEN, { offline: true });
export const PeopleWarnings = story(
  {
    everyone: { level: "view", chats: { all: true } },
    members: [
      { memberId: "member-ben", level: "view", chats: { all: false, main: [], tasks: [] } },
      { memberId: "member-anna", level: "chat", chats: { all: true } },
    ],
    exposure: {
      otherAccess: [
        { memberId: "member-anna", agents: 3, highest: "manage" },
        { memberId: "member-ben", agents: 2, highest: "chat" },
        { memberId: null, agents: 3, highest: "view" },
      ],
    },
  },
  [...OPEN, "levelFirst", "levelSecond"],
);
export const PeopleManageRow = story(
  {
    members: [
      { memberId: "member-ben", level: "manage", chats: { all: true } },
      { memberId: "member-anna", level: "view", chats: { all: false, main: [], tasks: [] } },
    ],
  },
  OPEN,
);
export const PeopleStale = story({ ...SHARED_LIST, failure: "stale" }, [...OPEN, "levelFirst", "save"]);
export const PeopleLongNames = story(
  {
    members: [
      { memberId: "member-bulk-0", level: "chat", chats: { all: true } },
      { memberId: "member-bulk-1", level: "view", chats: { all: false, main: ["share-ada"], tasks: [] } },
    ],
  },
  OPEN,
  { people: manyPeople(3, true) },
);
export const PeopleLongList = story({ members: manyMembers(40) }, OPEN, { people: manyPeople(200) });
export const PeopleLimitReached = story({ members: manyMembers(200) }, OPEN, { people: manyPeople(200) });
export const RemovePerson = story(SHARED_LIST, [...OPEN, "remove"]);
export const RemovePersonEveryoneApplies = story(
  { ...SHARED_LIST, everyone: { level: "chat", chats: { all: true } } },
  [...OPEN, "remove"],
);
export const AddPeople = story(SHARED_LIST, [...OPEN, "add"]);
export const AddPeopleEveryoneListed = story(
  { members: [{ memberId: "member-ben", level: "view", chats: { all: true } }] },
  [...OPEN, "add"],
  { people: SHARE_PEOPLE.filter((person) => person.role !== "member" || person.id === "member-ben") },
);
export const AddPeopleLoading = story(SHARED_LIST, [...OPEN, "add"], { members: "loading" });
export const AddPeopleError = story(SHARED_LIST, [...OPEN, "add"], { members: "error" });
export const ChooseChats = story(SHARED_LIST, [...OPEN, "pickSecond"]);
export const ChooseChatsAll = story(SHARED_LIST, [...OPEN, "pick"]);
export const ChooseChatsError = story({ ...SHARED_LIST, failure: "chats" }, [...OPEN, "pickSecond"]);
export const ChooseChatsMoreError = story({ ...SHARED_LIST, failure: "moreChats" }, [...OPEN, "pickSecond"], {
  project: { chats: storyChats(AGENT_IDS, 90) },
});
export const ChooseChatsLong = story(SHARED_LIST, [...OPEN, "pickSecond", "tickOne"], {
  project: { chats: storyChats(AGENT_IDS, 120, true) },
});
export const ChooseChatsRiskyLock = story(
  {
    members: [{ memberId: "member-ben", level: "chat", chats: { all: false, main: [], tasks: [] } }],
    exposure: { remoteScreenAllMembers: true, autoApproveAgents: 2, unlockedAgents: 2, needsTrust: true },
  },
  [...OPEN, "pick"],
  { project: { accessLevel: "open" } },
);
export const ChooseChatsNoAgents = story(SHARED_LIST, [...OPEN, "pickSecond"], { project: { agents: [], chats: [] } });
export const EveryoneRowStartedChats = story(
  { everyone: { level: "chat", chats: { all: false, main: [], tasks: [] } } },
  [...OPEN, "pick"],
  {
    project: {
      chats: [
        ...storyChats(AGENT_IDS, 3),
        { agentId: "share-ada", title: "Cy asked about shipping", minutesAgo: 30, startedBy: "member-cy" },
        {
          agentId: "share-ada",
          title: "Cy and the refund form",
          minutesAgo: 90,
          startedBy: "member-cy",
          startedHidden: true,
        },
      ],
    },
  },
);
export const TrustGate = story(
  {
    members: [{ memberId: "member-ben", level: "view", chats: { all: true } }],
    exposure: { unlockedAgents: 1, autoApproveAgents: 1, needsTrust: true },
  },
  [...OPEN, "levelFirst", "save"],
  { project: { accessLevel: "open" } },
);

export const PeopleNoPermission: Story = {
  render: () => (
    <SharingStory
      projects={[
        {
          ...ownerProject({ viewer: { myLevel: "manage", shared: true, chats: "all", ownerName: "Anna" } }),
          id: "share-docs",
          name: "Docs site",
        },
      ]}
    />
  ),
  play: sharingPlay("Docs site", ["settings"]),
};

export const PeopleOldServer: Story = {
  render: () => <SharingStory projects={[ownerProject({})]} options={{ servers: oldServers() }} />,
  play: sharingPlay(NAME, ["settings"]),
};
