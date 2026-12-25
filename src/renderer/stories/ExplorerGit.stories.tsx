import { fn } from "storybook/test";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import ExplorerPane from "../src/features/explorer/ExplorerPane";
import { createMockExplorer } from "../src/preview/mock-explorer";

const HOUR = 3_600_000;

const meta = {
  title: "Explorer/ChangesAndGit",
  component: ExplorerPane,
  args: {
    view: "git",
    serverId: "local",
    scope: { agentId: "story-agent" },
    chatSince: Date.now() - 24 * HOUR,
    onOpenLink: fn(),
  },
  render: (args) => (
    <div style={{ position: "relative", height: "820px", "--browser-panel-width": "380px" }}>
      <ExplorerPane {...args} port={createMockExplorer()} />
    </div>
  ),
  parameters: { layout: "fullscreen", a11y: { test: "error" } },
} satisfies Meta<typeof ExplorerPane>;

export default meta;

type Story = StoryObj<typeof meta>;

export const ChangesAndGitTree: Story = {};

export const WithoutChat: Story = {
  args: { chatSince: null },
};

export const Narrow: Story = {
  render: (args) => (
    <div style={{ position: "relative", height: "820px", "--browser-panel-width": "300px" }}>
      <ExplorerPane {...args} port={createMockExplorer()} />
    </div>
  ),
};

export const FoldersNotLoaded: Story = {
  render: (args) => {
    const port = createMockExplorer();
    let frame: HTMLDivElement | undefined;
    const roots: typeof port.roots = (...input) =>
      frame?.dataset.server === "online"
        ? port.roots(...input)
        : Promise.reject(new Error("The selected server is offline."));
    return (
      <div
        ref={(element) => {
          frame = element;
        }}
        data-server="offline"
        style={{ position: "relative", height: "820px", "--browser-panel-width": "380px" }}
      >
        <ExplorerPane {...args} port={{ ...port, roots }} />
      </div>
    );
  },
};
