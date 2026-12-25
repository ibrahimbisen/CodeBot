import { type AgentProviderStatus, type AgentStatus, DEFAULT_ADVANCED_FEATURES } from "@codebot/contracts/ipc";
import { TEAM_API_ROUTES } from "@codebot/contracts/team-api-routes";
import { ADVANCED_FEATURES_ROUTES } from "@codebot/contracts/team-protocol/advanced-features-v1";
import { AGENT_TASKS_CAPABILITY, AGENT_TASKS_ROUTES } from "@codebot/contracts/team-protocol/agent-tasks-v1";
import { AGENT_THREADS_CAPABILITY, AGENT_THREADS_ROUTES } from "@codebot/contracts/team-protocol/agent-threads-v1";
import { PROVIDERS_ADMIN_ROUTES } from "@codebot/contracts/team-protocol/providers-v1";
import { PROVIDERS_RUNTIMES_V2_ROUTES } from "@codebot/contracts/team-protocol/providers-v2";
import { PROVIDERS_SIGN_IN_V3_ROUTES } from "@codebot/contracts/team-protocol/providers-v3";
import type { TeamApiRequest } from "@codebot/team-client/team-api-requests";
import { Toaster } from "@codebot/ui";
import { type ComponentProps, onCleanup } from "solid-js";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { saveRemoteWorkspaceFrame } from "../src/features/servers/remote-workspace-frame";
import { WebWorkspace } from "../src/features/web-client/WebWorkspace";
import type { WebRuntimeFactory } from "../src/features/web-client/web-client-context";
import { WebHostOtherTabError } from "../src/features/web-client/web-host-lock";
import { WebHostIncompatibleError } from "../src/features/web-client/web-runtime";
import { createBenchWebRuntime } from "../src/preview/bench-web-runtime";
import { mockAccountCatalogFetch } from "../src/preview/mock-account-catalog";
import { createMockCodeBot } from "../src/preview/mock-codebot";
import { createMockWebRuntime, mockWebRuntimeFor } from "../src/preview/mock-web-runtime";
import { AGENT_ID, TABS_KEY, THREAD_OPTIONS } from "./agent-threads-fixtures";
import "../src/features/web-client/web-client.css";

const accountFetch = mockAccountCatalogFetch();

function BrowserWorkspace(props: ComponentProps<typeof WebWorkspace>) {
  const desktopApi = window.codebot;
  Reflect.deleteProperty(window, "codebot");
  onCleanup(() => {
    window.codebot = desktopApi;
  });
  return (
    <div class="web-app">
      <Toaster />
      <WebWorkspace {...props} />
    </div>
  );
}

const meta = {
  title: "Web/Workspace",
  component: WebWorkspace,
  parameters: { layout: "fullscreen" },
  args: {
    accountId: "preview-account",
    accountEmail: "you@example.com",
    accountName: "Preview User",
    accountFetch,
    onSessionCheck: async () => {},
    onLogout: async () => {},
    createRuntime: createMockWebRuntime,
  },
  render: (args) => <BrowserWorkspace {...args} />,
} satisfies Meta<typeof WebWorkspace>;
export default meta;
type Story = StoryObj<typeof meta>;

export const Connected: Story = {};

export const MarketplaceApp: Story = {
  args: { pluginSlug: "linear" },
};

export const LongConversation: Story = {
  args: { createRuntime: createBenchWebRuntime },
};

const noHostRuntime: WebRuntimeFactory = (...args) => ({
  ...createMockWebRuntime(...args),
  listHosts: async () => [],
});

const failedHostsRuntime: WebRuntimeFactory = (...args) => ({
  ...createMockWebRuntime(...args),
  listHosts: async () => {
    throw new Error("Host directory unavailable.");
  },
});

const otherTabRuntime: WebRuntimeFactory = (...args) => {
  const runtime = createMockWebRuntime(...args);
  return {
    ...runtime,
    connect: async (host, options) => {
      if (!options?.takeOver) throw new WebHostOtherTabError();
      return runtime.connect(host, options);
    },
  };
};

const incompatibleRuntime: WebRuntimeFactory = (...args) => ({
  ...createMockWebRuntime(...args),
  connect: async () => {
    throw new WebHostIncompatibleError(
      { appVersion: "0.40.0", protocol: { minimum: 1, maximum: 2 }, capabilities: [] },
      "host_update_required",
    );
  },
});

const SLOW_CONNECT_MS = 6_000;

const savedFrameSlowRuntime: WebRuntimeFactory = (accountId, events) => {
  const mock = createMockCodeBot();
  const runtime = mockWebRuntimeFor(mock, events);
  const saved = mock.api.agent.listAgents().then((agents) => {
    saveRemoteWorkspaceFrame(accountId, "preview-host", { agents, selectedAgentId: agents[0]?.id ?? null });
  });
  return {
    ...runtime,
    listHosts: async () => {
      await saved;
      return runtime.listHosts();
    },
    connect: async (host, options) => {
      await new Promise((resolve) => setTimeout(resolve, SLOW_CONNECT_MS));
      return runtime.connect(host, options);
    },
  };
};

export const SavedFrameSlowConnect: Story = {
  args: { createRuntime: savedFrameSlowRuntime },
};

export const NoHost: Story = {
  args: { accountEmail: "you@example.com", createRuntime: noHostRuntime },
};

export const HostsFailed: Story = {
  args: { accountEmail: "you@example.com", createRuntime: failedHostsRuntime },
};

export const OpenInAnotherTab: Story = {
  args: { accountEmail: "you@example.com", createRuntime: otherTabRuntime },
};

export const Incompatible: Story = {
  args: { accountEmail: "you@example.com", createRuntime: incompatibleRuntime },
};

const NEW_SERVER_ID = "cloud-server";

const newServerRuntime: WebRuntimeFactory = (accountId, events, accountFetch) => {
  const base = createMockWebRuntime(accountId, events, accountFetch);
  const team = createMockCodeBot();
  let status: AgentStatus = {
    phase: "blocked",
    cliVersion: null,
    auth: { kind: "unknown" },
    providers: [
      { id: "codex", state: "sign-in-required", version: "0.149.1", message: null },
      { id: "claude", state: "sign-in-required", version: "2.1.263", message: null },
      { id: "grok", state: "sign-in-required", version: "1.0.22", message: null },
    ],
    capabilities: { chat: "unavailable", browser: "ready", computerUse: "unavailable" },
    message: null,
    fullAccess: true,
  };
  const setClaude = (row: AgentProviderStatus) => {
    status = {
      ...status,
      providers: (status.providers ?? []).map((current) => (current.id === "claude" ? row : current)),
    };
  };
  const ready = (version: string) => ({ phase: "ready", progress: 100, message: null, version });
  const none = { phase: "not-downloaded", progress: null, message: null, version: null };
  const answers: Record<string, (body: unknown) => unknown> = {
    [PROVIDERS_RUNTIMES_V2_ROUTES.runtimesStatus]: () => ({
      revision: 1,
      providers: {
        codex: ready("0.149.1"),
        claude: ready("2.1.263"),
        grok: ready("1.0.22"),
        opencode: none,
        antigravity: none,
      },
      toolRuntimes: { bun: none },
    }),
    [ADVANCED_FEATURES_ROUTES.settings]: () => DEFAULT_ADVANCED_FEATURES,
    [PROVIDERS_ADMIN_ROUTES.customList]: () => [],
    [PROVIDERS_ADMIN_ROUTES.apiKeyState]: () => ({ status: "missing" }),
    [PROVIDERS_SIGN_IN_V3_ROUTES.codeLoginStart]: () => ({
      kind: "paste",
      verificationUrl: "https://claude.com/cai/oauth/authorize?code=true",
      expiresAt: Date.now() + 600_000,
    }),
    [PROVIDERS_SIGN_IN_V3_ROUTES.codeLoginSubmit]: () => {
      const claude = { id: "claude", version: "2.1.263", message: null } as const;
      setClaude({ ...claude, state: "sign-in-required", connectionState: "connecting" });
      window.setTimeout(() => {
        status = { ...status, phase: "ready" };
        setClaude({ ...claude, state: "available", email: "you@example.com" });
        events.event(NEW_SERVER_ID, { type: "status", status });
      }, 1500);
      return {};
    },
    [PROVIDERS_SIGN_IN_V3_ROUTES.codeLoginCancel]: () => ({}),
    [TEAM_API_ROUTES.agents.status]: () => status,
  };
  const request: TeamApiRequest = async (_method, path, decode, body) => {
    const answer = answers[path];
    if (!answer) throw new Error(`No preview answer for ${path}.`);
    return decode(answer(body));
  };
  let connected = NEW_SERVER_ID;
  const onNewServer = () => connected === NEW_SERVER_ID;
  return {
    ...base,
    listHosts: async () => {
      const [computer] = await base.listHosts();
      return computer ? [{ ...computer, hostId: NEW_SERVER_ID, name: "Cloud server" }, computer] : [];
    },
    connect: async (host) => {
      connected = host.hostId;
      const capabilities = await base.connect(host);
      events.connection({ hostId: host.hostId, state: "online", message: null });
      return onNewServer() ? [...capabilities, "providers-v1", "providers-v2", "providers-v3"] : capabilities;
    },
    listAgents: async () => (onNewServer() ? [] : base.listAgents()),
    status: async () => (onNewServer() ? status : base.status()),
    admin: { request, download: request, team: team.api.host },
    dispose: async () => {
      team.dispose();
      await base.dispose();
    },
  };
};

export const NewServer: Story = {
  args: { createRuntime: newServerRuntime },
};

const threadsRuntime: WebRuntimeFactory = (_accountId, events) => {
  const mock = createMockCodeBot(THREAD_OPTIONS);
  const base = mockWebRuntimeFor(mock, events);
  const agent = mock.api.agent;
  const answers: Record<string, (body: Record<string, string>) => Promise<unknown>> = {
    [ADVANCED_FEATURES_ROUTES.settings]: async () => DEFAULT_ADVANCED_FEATURES,
    [AGENT_TASKS_ROUTES.list]: (body) => agent.listTasks(body.agentId ?? ""),
    [AGENT_TASKS_ROUTES.read]: (body) => agent.readTask({ agentId: body.agentId ?? "", taskId: body.taskId ?? "" }),
    [AGENT_TASKS_ROUTES.start]: (body) =>
      agent.startTask({
        agentId: body.agentId ?? "",
        text: body.text ?? "",
        clientMessageId: body.clientMessageId ?? "",
      }),
    [AGENT_TASKS_ROUTES.send]: (body) =>
      agent.sendMessage({
        agentId: body.agentId ?? "",
        taskId: body.taskId ?? "",
        text: body.text ?? "",
        clientMessageId: body.clientMessageId ?? "",
      }),
    [AGENT_TASKS_ROUTES.stop]: (body) => agent.stopTask({ agentId: body.agentId ?? "", taskId: body.taskId ?? "" }),
    [AGENT_TASKS_ROUTES.close]: (body) => agent.closeTask({ agentId: body.agentId ?? "", taskId: body.taskId ?? "" }),
    [AGENT_TASKS_ROUTES.reopen]: (body) => agent.reopenTask({ agentId: body.agentId ?? "", taskId: body.taskId ?? "" }),
    [AGENT_THREADS_ROUTES.rename]: (body) =>
      agent.renameTask({ agentId: body.agentId ?? "", taskId: body.taskId ?? "", title: body.title ?? "" }),
    [AGENT_THREADS_ROUTES.delete]: (body) =>
      agent.deleteTask({ agentId: body.agentId ?? "", taskId: body.taskId ?? "" }),
  };
  const request: TeamApiRequest = async (_method, path, decode, body) => {
    const answer = answers[path];
    if (!answer) throw new Error(`No preview answer for ${path}.`);
    const fields: Record<string, string> = {};
    if (body && typeof body === "object")
      for (const [key, value] of Object.entries(body)) if (typeof value === "string") fields[key] = value;
    return decode((await answer(fields)) ?? {});
  };
  return {
    ...base,
    connect: async (host) => [...(await base.connect(host)), AGENT_TASKS_CAPABILITY, AGENT_THREADS_CAPABILITY],
    admin: { request, download: request, team: mock.api.host },
  };
};

export const Threads: Story = {
  args: { createRuntime: threadsRuntime },
  render: (args) => {
    localStorage.setItem(
      TABS_KEY,
      JSON.stringify({ "preview-host": { [AGENT_ID]: { open: ["pricing", "competitors"], active: "pricing" } } }),
    );
    return <BrowserWorkspace {...args} />;
  },
};

const otherTabServersRuntime: WebRuntimeFactory = (...args) => {
  const runtime = createMockWebRuntime(...args);
  return {
    ...runtime,
    listHosts: async () => {
      const [computer] = await runtime.listHosts();
      return computer ? [{ ...computer, hostId: NEW_SERVER_ID, name: "Cloud server" }, computer] : [];
    },
    connect: async (host, options) => {
      if (host.hostId === NEW_SERVER_ID && !options?.takeOver) throw new WebHostOtherTabError();
      return runtime.connect(host, options);
    },
  };
};

export const OpenInAnotherTabWithServers: Story = {
  args: { accountEmail: "you@example.com", createRuntime: otherTabServersRuntime },
};
