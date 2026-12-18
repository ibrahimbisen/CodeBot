import type { ChannelGuests, ServerGuests } from "@codebot/contracts/ipc";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { App } from "../src/App";
import { CodeBotPlayground } from "../src/preview/CodeBotPlayground";
import { createMockCodeBot } from "../src/preview/mock-codebot";
import { STORY_PRESENCE } from "./fixtures";
import { GROUP_CHAT_ID, groupChatSeeds } from "./group-chat-fixtures";
import { ServerSettingsStory, serverSettingsArgs } from "./server-settings-story";

const meta = {
  title: "Channels/Chat guests, inviter",
  component: App,
  parameters: { layout: "fullscreen" },
} satisfies Meta<typeof App>;

export default meta;
type Story = StoryObj<typeof meta>;

const GUEST = {
  memberId: "member-guest",
  name: "Dana Okafor",
  email: "dana@example.com",
};

function seeds() {
  return groupChatSeeds().map((seed) =>
    seed.channel.id === GROUP_CHAT_ID
      ? {
          ...seed,
          channel: {
            ...seed.channel,
            people: [...(seed.channel.people ?? []), { memberId: GUEST.memberId, since: "start" as const }],
          },
          guests: [GUEST],
          invites: [
            {
              inviteId: "invite-1",
              email: "sam@example.com",
              expiresAt: new Date(Date.now() + 5 * 24 * 3_600_000).toISOString(),
              expired: false,
              showEarlier: false,
              inviteUrl: "https://account.example.test/join?invite=invite-1",
            },
          ],
        }
      : seed,
  );
}

function Playground() {
  return (
    <CodeBotPlayground
      options={{
        channels: seeds(),
        advancedFeatures: { channels: true },
        presence: STORY_PRESENCE,
        teamMembers: STORY_PRESENCE.members,
      }}
      dependencies={{ createMock: createMockCodeBot, renderApp: () => <App /> }}
    />
  );
}

export const GroupChatWithGuest: Story = { render: () => <Playground /> };

const GUEST_ROW = {
  memberId: GUEST.memberId,
  name: GUEST.name,
  email: GUEST.email,
  channelId: GROUP_CHAT_ID,
  chatName: "Weekend trip",
  memberInvited: false,
};

export const ServerSettingsGuests: StoryObj = {
  render: () => (
    <ServerSettingsStory
      settings={{
        ...serverSettingsArgs(),
        initialSection: "members",
        serverGuests: {
          list: async (): Promise<ServerGuests> => ({
            guests: [
              GUEST_ROW,
              { ...GUEST_ROW, memberId: "member-lee", name: "Lee Park", email: "lee@example.com", chatName: null },
            ],
          }),
          act: async (): Promise<ChannelGuests> => ({
            invites: [],
            guests: [],
            mayAskAgents: false,
            canManage: true,
            canSetAgents: true,
            memberInviteUrl: "https://account.example.test/join?invite=member",
          }),
        },
      }}
    />
  ),
};
