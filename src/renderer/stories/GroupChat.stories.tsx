import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { App } from "../src/App";
import { CodeBotPlayground } from "../src/preview/CodeBotPlayground";
import { createMockCodeBot, type MockCodeBotControls, type MockCodeBotOptions } from "../src/preview/mock-codebot";
import { STORY_SERVERS } from "./fixtures";
import { groupChatSeeds } from "./group-chat-fixtures";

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
