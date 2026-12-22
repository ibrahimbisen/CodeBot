import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { App } from "../src/App";
import { LivePageWindow } from "../src/features/live-pages/LivePageWindow";
import { CodeBotPlayground } from "../src/preview/CodeBotPlayground";
import { createMockCodeBot, type MockCodeBotOptions } from "../src/preview/mock-codebot";

function signedInMock(options?: MockCodeBotOptions) {
  const mock = createMockCodeBot(options);
  mock.api.cloudSync = {
    ...mock.api.cloudSync,
    status: async () => ({ state: "signed-in", serverUrl: "https://cloud.example.com", account: "alex", error: null }),
  };
  return mock;
}

function SignedInApp(props: { options: MockCodeBotOptions }) {
  return (
    <CodeBotPlayground options={props.options} dependencies={{ createMock: signedInMock, renderApp: () => <App /> }} />
  );
}

const meta = {
  title: "Live Pages/Side panel",
  parameters: { layout: "fullscreen" },
} satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

export const InApp: Story = { render: () => <SignedInApp options={{ livePages: { count: 8 } }} /> };
export const InAppEmpty: Story = { render: () => <SignedInApp options={{ livePages: { count: 0 } }} /> };
export const InAppFailed: Story = { render: () => <SignedInApp options={{ livePages: { listing: "failed" } }} /> };
export const InAppSignedOut: Story = { render: () => <CodeBotPlayground /> };
export const OwnWindow: Story = {
  render: () => {
    window.codebot = signedInMock().api;
    return (
      <div class="live-window">
        <LivePageWindow target={{ path: "/Live pages/Travel plan.html", name: "Travel plan" }} />
      </div>
    );
  },
};
