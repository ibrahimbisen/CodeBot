import type { ServerSummary } from "@codebot/contracts/ipc";
import { ServerMenu } from "@codebot/ui/features/servers/ServerMenu";
import { fn } from "storybook/test";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { STORY_SERVERS } from "./fixtures";

const [LOCAL] = STORY_SERVERS;
const TEAM: ServerSummary = STORY_SERVERS.find((server) => server.id === "team") ?? LOCAL;
const RESEARCH: ServerSummary | undefined = STORY_SERVERS.find((server) => server.state === "offline");

const MANY_SERVERS: ServerSummary[] = [
  LOCAL,
  TEAM,
  ...(RESEARCH ? [RESEARCH] : []),
  ...Array.from({ length: 6 }, (_, index) => ({
    ...TEAM,
    id: `remote-${index + 1}`,
    name: `Remote server ${index + 1}`,
    state: index % 3 === 2 ? ("connecting" as const) : ("online" as const),
  })),
];

const LONG_NAMES: ServerSummary[] = [
  { ...LOCAL, name: "MacBook Pro of the design and research team in the main office" },
  { ...TEAM, name: "Omer's Mac Mini in the back room next to the printer", notificationsMuted: true },
  ...(RESEARCH ? [{ ...RESEARCH, name: "Research server with a very long name that does not fit" }] : []),
];

const args: Parameters<typeof ServerMenu>[0] = {
  rail: true,
  view: "menu",
  serverName: LOCAL.name,
  servers: STORY_SERVERS,
  onViewChange: fn(),
  onSelect: fn(),
  onAdd: fn(),
  onSetMuted: fn(),
  onOpenNotificationSettings: fn(),
  onOpenSettings: fn(),
  onOpenRemoteWindow: fn(),
  canOpenRemoteWindow: () => true,
  onHide: fn(),
  canHide: () => true,
};

const meta = {
  title: "Navigation/ServerMenu",
  component: ServerMenu,
  args,
  decorators: [
    (Story) => (
      <div style={{ display: "flex", "align-items": "flex-end", height: "100vh", padding: "16px" }}>{Story()}</div>
    ),
  ],
  parameters: { layout: "fullscreen" },
} satisfies Meta<typeof ServerMenu>;

export default meta;
type Story = StoryObj<typeof meta>;

export const OneServer: Story = { args: { servers: [LOCAL] } };

export const TwoServers: Story = { args: { servers: [LOCAL, TEAM] } };

export const ThreeServers: Story = {};

export const ManyServers: Story = {
  args: {
    servers: MANY_SERVERS,
    hiddenServers: [
      { id: "hidden-1", name: "Old build box", logoUrl: null },
      { id: "hidden-2", name: "Staging server", logoUrl: null },
    ],
  },
};

export const LongNames: Story = { args: { servers: LONG_NAMES, serverName: LONG_NAMES[0]?.name ?? "" } };
