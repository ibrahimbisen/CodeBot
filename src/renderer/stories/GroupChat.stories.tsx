import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { App } from "../src/App";
import { CodeBotPlayground } from "../src/preview/CodeBotPlayground";
import { createMockCodeBot, type MockCodeBotControls, type MockCodeBotOptions } from "../src/preview/mock-codebot";
import { STORY_HOST_STATUS, STORY_PRESENCE, STORY_SERVERS, STORY_TEAM_MEMBERS } from "./fixtures";
import { askedChatSeed, groupChatSeeds } from "./group-chat-fixtures";

declare global {
  interface Window {
    groupChatMock?: MockCodeBotControls;
  }
}

const meta = {
  title: "Channels/Group chat",
  component: App,
  parameters: { layout: "fullscreen" },
} satisfies Meta<typeof App>;

export default meta;
type Story = StoryObj<typeof meta>;

const [localServer] = STORY_SERVERS;

const PHOTO =
  "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 80 80'%3E%3Crect width='80' height='80' fill='%238fb9c9'/%3E%3Cpath d='M0 80V58l22-18 16 14 18-22 24 22v26z' fill='%23355c4b'/%3E%3Ccircle cx='58' cy='18' r='9' fill='%23fbe3a1'/%3E%3C/svg%3E";

function withPhoto<Member extends { id: string }>(member: Member) {
  return member.id === "member-maya" ? { ...member, avatarUrl: PHOTO } : member;
}

function GroupChatPlayground(props: { options?: MockCodeBotOptions }) {
  return (
    <CodeBotPlayground
      options={{ channels: groupChatSeeds(), advancedFeatures: { channels: true }, ...props.options }}
      dependencies={{
        createMock: (options) => {
          const mock = createMockCodeBot(options);
          window.groupChatMock = mock;
          return mock;
        },
        renderApp: () => <App />,
      }}
    />
  );
}

export const Playground: Story = {
  render: () => <GroupChatPlayground />,
};

export const AgentsAsked: Story = {
  render: () => <GroupChatPlayground options={{ channels: [askedChatSeed("host")] }} />,
};

export const WithPhoto: Story = {
  render: () => (
    <GroupChatPlayground
      options={{
        teamMembers: STORY_TEAM_MEMBERS.map(withPhoto),
        presence: { ...STORY_PRESENCE, members: STORY_PRESENCE.members.map(withPhoto) },
      }}
    />
  ),
};

export const HostOffline: Story = {
  render: () => (
    <GroupChatPlayground options={{ servers: localServer ? [{ ...localServer, state: "offline" }] : [] }} />
  ),
};

export const NoOtherPeople: Story = {
  render: () => (
    <GroupChatPlayground
      options={{
        presence: {
          serverId: "local",
          updatedAt: new Date().toISOString(),
          members: [
            {
              id: "member-self",
              username: "norbert",
              email: "person@example.com",
              name: "Norbert",
              role: "owner",
              createdAt: "2026-01-10T08:00:00.000Z",
              disabled: false,
              online: true,
              typingAgentId: null,
            },
          ],
        },
      }}
    />
  ),
};

export const NotPublished: Story = {
  render: () => (
    <GroupChatPlayground options={{ hostStatus: { ...STORY_HOST_STATUS, phase: "idle", apiOnline: false } }} />
  ),
};
