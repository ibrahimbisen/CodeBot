import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { App } from "../src/App";
import { CodeBotPlayground } from "../src/preview/CodeBotPlayground";
import {
  DEFAULT_SCENARIO,
  EVERY_STATE,
  fakePeople,
  LONG_PEOPLE,
  OWNER_PEOPLE,
  type Scenario,
  scenarioMock,
} from "./add-people-scenarios";
import { STORY_PRESENCE } from "./fixtures";
import { groupChatSeeds } from "./group-chat-fixtures";

const meta = {
  title: "Channels/Add people, easy invitation",
  component: App,
  parameters: { layout: "fullscreen" },
} satisfies Meta<typeof App>;

export default meta;
type Story = StoryObj<typeof meta>;

const ONLY_ME = {
  ...STORY_PRESENCE,
  members: STORY_PRESENCE.members.filter((member) => member.id === "member-self").slice(0, 1),
};

function seeds() {
  return groupChatSeeds().map((seed) =>
    seed.channel.id === "group-empty"
      ? {
          ...seed,
          channel: {
            ...seed.channel,
            name: "Hexis Group Chat Gang",
            members: [{ agentId: "research" }, { agentId: "sales" }],
            leadAgentId: "research",
            people: [{ memberId: "member-self", since: "start" as const }],
          },
        }
      : seed,
  );
}

const OLD_INVITES = [
  {
    inviteId: "old-1",
    email: "robin@example.com",
    expiresAt: new Date(Date.now() + 5 * 24 * 3_600_000).toISOString(),
    expired: false,
    showEarlier: false,
    inviteUrl: "https://account.example.test/join?invite=old-1",
  },
  {
    inviteId: "old-2",
    email: "avery@example.com",
    expiresAt: new Date(Date.now() - 24 * 3_600_000).toISOString(),
    expired: true,
    showEarlier: false,
  },
];

function Playground(props: { scenario: Partial<Scenario>; presence?: "only-me" | "team"; oldInvites?: boolean }) {
  delete window.codebotLocalPeople;
  const presence = props.presence === "team" ? STORY_PRESENCE : ONLY_ME;
  return (
    <CodeBotPlayground
      options={{
        channels: props.oldInvites
          ? seeds().map((seed) => (seed.channel.id === "group-weekend" ? { ...seed, invites: OLD_INVITES } : seed))
          : seeds(),
        advancedFeatures: { channels: true },
        presence,
        teamMembers: presence.members,
      }}
      dependencies={{
        createMock: scenarioMock({ ...DEFAULT_SCENARIO, ...props.scenario }),
        renderApp: () => <App />,
      }}
    />
  );
}

export const NoPeople: Story = { render: () => <Playground scenario={{ people: [] }} /> };
export const ThreePeople: Story = { render: () => <Playground scenario={{}} /> };
export const OwnerSeesWaiting: Story = { render: () => <Playground scenario={{ people: OWNER_PEOPLE }} /> };
export const TwoHundredPeople: Story = { render: () => <Playground scenario={{ people: fakePeople(200, 9) }} /> };
export const LongNames: Story = { render: () => <Playground scenario={{ people: LONG_PEOPLE }} /> };
export const SlowSend: Story = { render: () => <Playground scenario={{ sendMs: 60_000 }} /> };
export const SendFails: Story = {
  render: () => <Playground scenario={{ failWith: "Could not send. Try again." }} />,
};
export const MailOn: Story = { render: () => <Playground scenario={{ delivery: "email" }} /> };
export const OldService: Story = {
  render: () => <Playground scenario={{ directory: "old", delivery: "link" }} />,
};
export const OldMac: Story = {
  render: () => <Playground scenario={{ host: "old", directory: "old" }} />,
};
export const ServiceOffline: Story = {
  render: () => <Playground scenario={{ directory: "offline", failWith: "Could not send. Try again." }} />,
};
export const WithTeam: Story = {
  render: () => <Playground presence="team" scenario={{}} />,
};
export const EveryState: Story = {
  render: () => <Playground presence="team" scenario={{ invitations: EVERY_STATE }} />,
};
export const EveryStateOldMac: Story = {
  render: () => <Playground presence="team" oldInvites scenario={{ invitations: EVERY_STATE, host: "old" }} />,
};
