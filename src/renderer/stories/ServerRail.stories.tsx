import { ServerRail } from "@codebot/ui/features/servers/ServerRail";
import { createMemo, createSignal } from "solid-js";
import { fn } from "storybook/test";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { STORY_SERVERS } from "./fixtures";

const args: Parameters<typeof ServerRail>[0] = {
  servers: STORY_SERVERS,
  onSelect: fn(),
  onSetMuted: fn(),
  onOpenNotificationSettings: fn(),
  onReorder: fn(),
  onAdd: fn(),
  onOpenSettings: fn(),
  onOpenRemoteWindow: fn(),
  canOpenRemoteWindow: () => true,
  onLeave: fn(),
  onDelete: fn(),
  canDelete: (serverId) => serverId === "6f1c2d3e-4b5a-4c6d-8e7f-9a0b1c2d3e4f",
};

const FAILED_TRY = {
  code: "network_unavailable",
  message: "Mac Mini can't be reached.",
  retryable: true,
  reference: "transport/connect_timeout_path",
} as const;

const MANY_SERVERS = createManyServers();

function createManyServers() {
  const local = STORY_SERVERS.find((server) => server.kind === "local");
  const remote = STORY_SERVERS.find((server) => server.kind === "remote");
  if (!local || !remote) return STORY_SERVERS;
  return [
    local,
    ...Array.from({ length: 16 }, (_, index) => ({
      ...remote,
      id: `remote-${index + 1}`,
      name: `Remote server ${index + 1}`,
      active: false,
      logoUrl: null,
    })),
  ];
}

function createUnreachableServers() {
  const local = STORY_SERVERS.find((server) => server.kind === "local");
  const remote = STORY_SERVERS.find((server) => server.kind === "remote");
  if (!local || !remote) return STORY_SERVERS;
  return [
    { ...local, active: false },
    { ...remote, id: "reachable", name: "Team", state: "online" as const, active: false },
    ...["Mac Mini", "Studio", "Laptop"].map((name, index) => ({
      ...remote,
      id: `unreachable-${index}`,
      name,
      state: "offline" as const,
      issue: FAILED_TRY,
      active: index === 1,
      notificationsMuted: index === 2,
    })),
  ];
}

function InteractiveServerRail(props: Parameters<typeof ServerRail>[0]) {
  const [activeServerOverride, setActiveServerOverride] = createSignal<string>();
  const [serverOrder, setServerOrder] = createSignal(props.servers.map((server) => server.id));
  const activeServerId = createMemo(
    () => activeServerOverride() ?? props.servers.find((server) => server.active)?.id ?? props.servers[0]?.id,
  );
  const storyServers = createMemo(() =>
    serverOrder().flatMap((serverId) => {
      const server = props.servers.find((candidate) => candidate.id === serverId);
      return server ? [{ ...server, active: server.id === activeServerId() }] : [];
    }),
  );
  return (
    <ServerRail
      servers={storyServers()}
      onSelect={(serverId) => {
        setActiveServerOverride(serverId);
        props.onSelect(serverId);
      }}
      onReorder={(serverIds) => {
        setServerOrder([
          ...props.servers.filter((server) => server.kind === "local").map((server) => server.id),
          ...serverIds,
        ]);
        props.onReorder(serverIds);
      }}
      onSetMuted={props.onSetMuted}
      onOpenNotificationSettings={props.onOpenNotificationSettings}
      onAdd={props.onAdd}
      onOpenSettings={props.onOpenSettings}
      onLeave={props.onLeave}
      onDelete={props.onDelete}
      canDelete={props.canDelete}
      onOpenRemoteWindow={props.onOpenRemoteWindow}
      canOpenRemoteWindow={props.canOpenRemoteWindow}
    />
  );
}

const meta = {
  title: "Navigation/ServerRail",
  component: ServerRail,
  render: (storyArgs) => <InteractiveServerRail {...storyArgs} />,
  args,
  decorators: [(Story) => <div class="app-frame app-frame-edge app-frame-with-server-rail">{Story()}</div>],
  parameters: { layout: "fullscreen" },
} satisfies Meta<typeof ServerRail>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Populated: Story = {};

export const OfflineRemote: Story = {
  args: {
    servers: STORY_SERVERS.map((server) =>
      server.kind === "remote" ? { ...server, state: "offline" as const } : server,
    ),
  },
};

/** A try failed: the remote icons are gray at once. One is selected and one is muted. Local stays in color. */
export const Unreachable: Story = {
  args: { servers: createUnreachableServers() },
};

export const ManyServers: Story = {
  args: { servers: MANY_SERVERS },
};

export const SortableServers: Story = {
  args: { servers: MANY_SERVERS.slice(0, 4) },
};

export const RemoteSelected: Story = {
  args: {
    servers: STORY_SERVERS.map((server) => ({ ...server, active: server.kind === "remote" })),
  },
};

export const JoinedServer: Story = {
  args: {
    servers: STORY_SERVERS.map((server) => (server.id === "team" ? { ...server, role: "member" as const } : server)),
  },
};

export const Muted: Story = {
  args: { servers: STORY_SERVERS.map((server) => ({ ...server, notificationsMuted: server.kind === "remote" })) },
};

export const MutedUntil: Story = {
  args: {
    servers: STORY_SERVERS.map((server) =>
      server.kind === "remote"
        ? {
            ...server,
            notificationsMuted: true,
            notificationsMutedUntil: Date.now() + 3_600_000,
            notificationLevel: "needs-me" as const,
          }
        : server,
    ),
  },
};
