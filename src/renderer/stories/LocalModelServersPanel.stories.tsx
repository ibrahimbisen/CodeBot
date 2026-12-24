import { LocalModelServersPanel } from "@codebot/ui/features/status-bar/LocalModelServersPanel";
import { fn } from "storybook/test";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { LOCAL_MODEL_SERVER_FIXTURES } from "../src/preview/mock-local-model-servers";

const meta = {
  title: "Status/Local servers",
  component: LocalModelServersPanel,
  args: {
    machines: LOCAL_MODEL_SERVER_FIXTURES,
    refreshing: false,
    onRefresh: fn(),
    onSubmit: async () => undefined,
    onRemove: async () => undefined,
    onTest: async () => {
      throw new Error("No machine in Storybook.");
    },
    onScan: async () => [],
  },
  parameters: { layout: "padded", a11y: { test: "error" } },
} satisfies Meta<typeof LocalModelServersPanel>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Machines: Story = {};
export const NoMachine: Story = { args: { machines: [] } };
