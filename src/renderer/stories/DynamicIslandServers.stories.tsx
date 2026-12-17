import type {
  AgentEvent,
  AgentPromptQuestion,
  ClientAgentSummary,
  DynamicIslandAction,
  DynamicIslandPresentation,
  ScopedAgentEvent,
  ServerSummary,
} from "@codebot/contracts/ipc";
import type { JSX } from "@solidjs/web";
import { createSignal, For, flush } from "solid-js";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { App } from "../src/App";
import { DynamicIslandSurface } from "../src/features/dynamic-island/DynamicIslandSurface";
import { CodeBotPlayground } from "../src/preview/CodeBotPlayground";
import { createMockCodeBot, type MockCodeBotControls, type MockCodeBotOptions } from "../src/preview/mock-codebot";
import { requireFixture, STORY_AGENT_SUMMARIES, STORY_SERVERS } from "./fixtures";

type ServerScenario = "three" | "one" | "oneConnected" | "longNames";

const LOCAL = requireFixture(STORY_SERVERS[0], "Local server");
const REMOTE = requireFixture(STORY_SERVERS[1], "Remote server");
const AGENT = requireFixture(STORY_AGENT_SUMMARIES[0], "Story agent");
const DEVELOPER = "developer";
const REQUEST_ID = "request-1";

const SERVERS: Record<ServerScenario, ServerSummary[]> = {
  three: [
    { ...LOCAL, name: "MacBook" },
    { ...REMOTE, id: "studio", name: "Studio" },
    { ...REMOTE, id: "office", name: "Office Mac mini" },
  ],
  one: [{ ...LOCAL, name: "MacBook" }],
  oneConnected: [
    { ...LOCAL, name: "MacBook" },
    { ...REMOTE, id: "studio", name: "Studio", state: "offline" },
  ],
  longNames: [
    { ...LOCAL, name: "MacBook" },
    { ...REMOTE, id: "berlin", name: "Production builder Berlin east" },
    { ...REMOTE, id: "paris", name: "Production builder Paris, east" },
  ],
};

const QUESTIONS: Record<string, string> = {
  local: "Which plant should I order first?",
  studio: "Which branch should I release?",
  office: "Which month should the invoice report cover?",
  berlin: "Which branch should I release?",
  paris: "Which region should I start with?",
};

const ANSWERS: Record<string, [string, string]> = {
  local: ["Tomato", "Basil"],
  studio: ["main", "next"],
  office: ["October", "November"],
  berlin: ["main", "next"],
  paris: ["Europe", "Asia"],
};

const TASKS: Record<string, string> = {
  local: "Comparing seed prices for the garden",
  studio: "Running the release checks",
  office: "Matching invoices to bank payments",
  berlin: "Running the release checks",
  paris: "Copying the build cache",
};

function agent(id: string, name: string): ClientAgentSummary {
  return { ...AGENT, id, name, threadId: threadId(id), avatarSeed: id, avatarHue: id === DEVELOPER ? 245 : 185 };
}

function threadId(agentId: string): string {
  return `thread-${agentId}`;
}

const AGENTS = [agent(DEVELOPER, "Developer"), agent("helper", "Developer")];

function question(serverId: string): AgentPromptQuestion {
  return {
    id: "choice",
    header: "",
    question: QUESTIONS[serverId] ?? "Which one should I use?",
    isSecret: false,
    options: (ANSWERS[serverId] ?? ["Yes", "No"]).map((label) => ({ label, description: "" })),
  };
}

const turn = (agentId: string) => ({ agentId, threadId: threadId(agentId), turnId: `turn-${agentId}` });

function workEvents(serverId: string, agentId: string): AgentEvent[] {
  return [
    { type: "turn-started", ...turn(agentId) },
    { type: "turn-progress", ...turn(agentId), detail: TASKS[serverId] ?? "Working" },
  ];
}

function questionEvent(serverId: string): AgentEvent {
  return { type: "prompt", ...turn(DEVELOPER), requestId: REQUEST_ID, questions: [question(serverId)] };
}

function approvalEvent(serverId: string): AgentEvent {
  return {
    type: "approval",
    approval: {
      ...turn(DEVELOPER),
      requestId: REQUEST_ID,
      kind: "command",
      command: `deploy --target ${serverId}`,
      cwd: "/mock/project",
      reason: null,
      grantRoot: null,
      permissions: null,
    },
  };
}

function IslandServersDemo(props: { scenario: ServerScenario }): JSX.Element {
  const servers = SERVERS[props.scenario];
  const remoteIds = servers.filter((server) => server.id !== "local").map((server) => server.id);
  const online = servers.filter((server) => server.state === "online").map((server) => server.id);
  const scopedListeners = new Set<(event: ScopedAgentEvent) => void>();
  const presentationListeners = new Set<(presentation: DynamicIslandPresentation) => void>();
  const actionListeners = new Set<(action: DynamicIslandAction) => void>();
  const [actions, setActions] = createSignal<string[]>([]);
  let mock: MockCodeBotControls | undefined;

  function createMock(options?: MockCodeBotOptions): MockCodeBotControls {
    const created = createMockCodeBot(options);
    const { agent: agentApi, dynamicIsland } = created.api;
    const onScopedEvent = agentApi.onScopedEvent;
    created.api.agent = {
      ...agentApi,
      onScopedEvent: (listener) => {
        scopedListeners.add(listener);
        const stop = onScopedEvent(listener);
        return () => {
          scopedListeners.delete(listener);
          stop();
        };
      },
    };
    created.api.dynamicIsland = {
      ...dynamicIsland,
      publishPresentation: async (presentation) => {
        await dynamicIsland.publishPresentation(presentation);
        for (const listener of presentationListeners) listener(structuredClone(presentation));
      },
      onPresentation: (listener) => {
        presentationListeners.add(listener);
        return () => presentationListeners.delete(listener);
      },
      performAction: async (action) => {
        flush(() => setActions((current) => [...current, JSON.stringify(action)]));
        for (const listener of actionListeners) listener(structuredClone(action));
      },
      onAction: (listener) => {
        actionListeners.add(listener);
        return () => actionListeners.delete(listener);
      },
    };
    mock = created;
    return created;
  }

  function emit(serverId: string, event: AgentEvent): void {
    if (serverId === "local") mock?.emitAgentEvent(event);
    else for (const listener of scopedListeners) listener({ serverId, event });
  }

  function work(): void {
    for (const serverId of online) {
      if (serverId !== "local") emit(serverId, { type: "agents-changed", agents: AGENTS });
      for (const event of workEvents(serverId, "helper")) emit(serverId, event);
    }
  }

  function finish(): void {
    for (const serverId of online.filter((id) => id !== first))
      emit(serverId, { type: "turn-completed", ...turn("helper"), status: "completed" });
  }

  function ask(serverIds: readonly string[], request: (serverId: string) => AgentEvent): void {
    for (const serverId of serverIds) {
      const [started] = workEvents(serverId, DEVELOPER);
      if (started) emit(serverId, started);
      emit(serverId, request(serverId));
    }
  }

  const first = remoteIds.find((id) => online.includes(id)) ?? "local";
  const steps: [string, () => void][] = [
    ["Start work", work],
    ["Finish work", finish],
    ["Ask one question", () => ask([first], questionEvent)],
    ["Ask on every server", () => ask(online, questionEvent)],
    ["Ask for approvals", () => ask(online, approvalEvent)],
  ];

  return (
    <>
      <CodeBotPlayground
        dependencies={{ createMock, renderApp: () => <App /> }}
        options={{
          servers,
          agents: [],
          projects: [
            {
              id: "project-garden",
              name: "Garden plan",
              mainFolder: "/Users/demo/Projects/garden",
              agents: [{ id: DEVELOPER, name: "Developer", role: "Developer" }],
            },
            {
              id: "project-shop",
              name: "Web shop",
              mainFolder: "/Users/demo/Projects/shop",
              agents: [{ id: "helper", name: "Developer", role: "Developer" }],
            },
          ],
        }}
      />
      <div style={{ position: "fixed", inset: "0 0 auto", "z-index": 1000, "pointer-events": "none" }}>
        <DynamicIslandSurface />
      </div>
      <aside
        aria-label="Island test controls"
        style={{
          position: "fixed",
          inset: "auto 0 0",
          "z-index": 1000,
          background: "var(--codebot-surface)",
          padding: "var(--codebot-space-2)",
        }}
      >
        <For each={steps}>
          {([label, run]) => (
            <button type="button" onClick={run}>
              {label}
            </button>
          )}
        </For>
        <ol aria-label="Island actions">
          <For each={actions()}>{(action) => <li>{action}</li>}</For>
        </ol>
      </aside>
    </>
  );
}

const meta = {
  title: "Window/Dynamic Island/Servers",
  component: IslandServersDemo,
  args: { scenario: "three" },
  argTypes: { scenario: { control: "select", options: ["three", "one", "oneConnected", "longNames"] } },
  parameters: { layout: "fullscreen" },
} satisfies Meta<typeof IslandServersDemo>;

export default meta;
type Story = StoryObj<typeof meta>;

export const ThreeServers: Story = {};

export const OneServer: Story = { args: { scenario: "one" } };

export const OneConnected: Story = { args: { scenario: "oneConnected" } };

export const LongNames: Story = { args: { scenario: "longNames" } };
