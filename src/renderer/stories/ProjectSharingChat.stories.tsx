import type { Meta, StoryObj } from "storybook-solidjs-vite";
import type { MockProjectSeed } from "../src/preview/mock-projects";
import {
  ownerProject,
  revokeMainChatOnDemand,
  SHARE_AGENTS,
  SharingStory,
  type StoryStep,
  sharingPlay,
  storyChats,
} from "./project-sharing-story";

const meta = {
  title: "Projects/Sharing/Chat",
  parameters: { layout: "fullscreen" },
} satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

type Viewer = NonNullable<NonNullable<MockProjectSeed["sharing"]>["viewer"]>;

const viewer = (value: Partial<Viewer>): Viewer => ({
  myLevel: "chat",
  shared: true,
  chats: "picked",
  ownerName: "Anna",
  ...value,
});

const AGENT_IDS = SHARE_AGENTS.map((agent) => agent.id);

function memberProject(value: Partial<Viewer>, extra: Partial<MockProjectSeed> = {}): MockProjectSeed {
  return {
    ...ownerProject({ viewer: viewer(value) }),
    id: "share-shop",
    name: "Web shop",
    ...extra,
  };
}

const closedAgents = SHARE_AGENTS.map((agent, index) => ({ ...agent, mainChatClosed: index === 0 }));

function story(
  project: MockProjectSeed,
  steps: StoryStep[],
  setup?: Parameters<typeof SharingStory>[0]["setup"],
): Story {
  return {
    render: () => <SharingStory projects={[project]} {...(setup ? { setup } : {})} />,
    play: sharingPlay("Web shop", steps),
  };
}

export const ClosedMainChat = story(memberProject({}, { agents: closedAgents, chats: storyChats(AGENT_IDS, 3) }), [
  "openAda",
]);

export const ClosedMainView = story(
  memberProject({ myLevel: "view" }, { agents: closedAgents, chats: storyChats(AGENT_IDS, 3) }),
  ["openAda"],
);

export const ClosedMainNoChats = story(memberProject({ myLevel: "view" }, { agents: closedAgents, chats: [] }), [
  "openAda",
]);

export const ClosedMainNoChatsCanChat = story(memberProject({}, { agents: closedAgents, chats: [] }), ["openAda"]);

export const ClosedMainLongName = story(
  memberProject(
    { ownerName: "Alexandra-Bartholomew Montgomery-Featherstonehaugh of Wolverhampton" },
    {
      agents: closedAgents.map((agent, index) =>
        index === 0 ? { ...agent, name: "Ada the extremely long named reviewer of everything" } : agent,
      ),
      chats: storyChats(AGENT_IDS, 3),
    },
  ),
  ["openAda"],
);

export const ViewOnlyMain = story(
  memberProject({ myLevel: "view", chats: "all" }, { chats: storyChats(AGENT_IDS, 3) }),
  ["openAda"],
);

export const EndedChat = story(
  memberProject({}, { agents: SHARE_AGENTS, chats: storyChats(AGENT_IDS, 3) }),
  ["openAda", "revoke"],
  revokeMainChatOnDemand,
);
