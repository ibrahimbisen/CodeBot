import type { AgentBackgroundProcess, BackgroundProcess, ConversationSubagent } from "@codebot/contracts/ipc";
import { BackgroundActivityPanel } from "@codebot/ui/features/agents/BackgroundActivity";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import type { Meta, StoryObj } from "storybook-solidjs-vite";

const STARTED = Date.now();
const AGENT_ID = "chief";

function at(secondsAgo: number): string {
  return new Date(STARTED - secondsAgo * 1_000).toISOString();
}

const RUNNING_SUBAGENTS: ConversationSubagent[] = [
  {
    id: "pricing",
    title: "Check the pricing page against the plan limits",
    agentType: "Explore",
    prompt:
      "Check the pricing page against the plan limits. Give the file and line of each finding. Do not change files.",
    status: "running",
    startedAt: at(48),
    endedAt: null,
    steps: [
      {
        id: "pricing:0",
        kind: "thinking",
        text: "The pricing page probably reads its limits from a shared plan table.",
      },
      { id: "pricing:1", kind: "search", text: "agentLimit" },
      { id: "pricing:2", kind: "read", text: "apps/auth-api/src/components/pricing/PricingPage.tsx" },
    ],
    error: null,
    background: true,
  },
];

const FINISHED_SUBAGENTS: ConversationSubagent[] = [
  {
    id: "notes",
    title: "Write the release notes for 0.42",
    agentType: "general-purpose",
    prompt: "Write the release notes for 0.42 from changelog.d. Group them into New, Better and Fixed.",
    status: "completed",
    startedAt: at(900),
    endedAt: at(780),
    steps: [
      { id: "notes:0", kind: "command", text: "git log v0.41.0..HEAD --oneline" },
      { id: "notes:1", kind: "edit", text: "release-notes-0.42.md" },
      { id: "notes:2", kind: "text", text: "The draft has 12 entries in 3 groups: New, Better and Fixed." },
    ],
    error: null,
  },
  {
    id: "staging",
    title: "Read the staging logs",
    agentType: "general-purpose",
    prompt: "Read the staging logs of the last hour and list each error.",
    status: "failed",
    startedAt: at(1_500),
    endedAt: at(1_440),
    steps: [{ id: "staging:0", kind: "command", text: "wrangler tail codebot-staging --format=json" }],
    error: "Wrangler is not signed in.",
  },
];

const RUNNING_PROCESSES: AgentBackgroundProcess[] = [
  {
    agentId: AGENT_ID,
    id: "b7k2p9",
    kind: "local_bash",
    title: "Run the end-to-end tests",
    command: "bun run test:e2e -- --grep checkout",
    status: "running",
    startedAt: at(95),
    endedAt: null,
    exitCode: null,
    summary: null,
    output: null,
  },
  {
    agentId: AGENT_ID,
    id: "m3x8q1",
    kind: "monitor",
    title: "Watch the deploy log for errors",
    command: "tail -f deploy.log | grep --line-buffered ERROR",
    status: "running",
    startedAt: at(310),
    endedAt: null,
    exitCode: null,
    summary: null,
    output: null,
  },
];

const FINISHED_PROCESSES: AgentBackgroundProcess[] = [
  {
    agentId: AGENT_ID,
    id: "b1c4d7",
    kind: "local_bash",
    title: "Build the web client",
    command: "bun run build:web",
    status: "completed",
    startedAt: at(1_200),
    endedAt: at(1_130),
    exitCode: 0,
    summary: 'Background command "Build the web client" completed (exit code 0)',
    output:
      "vite v7.1.4 building for production...\n✓ 1843 modules transformed.\ndist/index.html  1.21 kB\ndist/assets/index.js  812.40 kB\n✓ built in 41.20s",
  },
  {
    agentId: AGENT_ID,
    id: "b9e2f5",
    kind: "local_bash",
    title: "Run the type check",
    command: "bun run typecheck:renderer",
    status: "failed",
    startedAt: at(2_000),
    endedAt: at(1_960),
    exitCode: 2,
    summary: 'Background command "Run the type check" failed with exit code 2',
    output:
      "src/renderer/src/features/billing/Plans.tsx(42,7): error TS2322: Type 'string' is not assignable to type 'number'.",
  },
  {
    agentId: AGENT_ID,
    id: "b0a3c6",
    kind: "local_bash",
    title: "Start the preview server",
    command: "bun run preview --port 4173",
    status: "stopped",
    startedAt: at(4_000),
    endedAt: at(3_400),
    exitCode: null,
    summary: null,
    output: null,
  },
];

const PROGRAMS: BackgroundProcess[] = [
  {
    id: "41922:1764800000000",
    pid: 41_922,
    command: "node node_modules/.bin/vite --port 5173",
    startedAt: STARTED - 3_600_000,
    ports: [5173],
    agentId: AGENT_ID,
  },
];

function PopoverSurface(props: { children: JSX.Element }) {
  const { t } = useText();
  return (
    <div class="ui-popover-menu-surface background-activity-popover">
      <p class="background-activity-title">{t("agent.background.title")}</p>
      {props.children}
    </div>
  );
}

const meta = {
  title: "Agents/Background activity",
  component: BackgroundActivityPanel,
  args: { subagents: [], processes: [] },
  parameters: { layout: "centered", a11y: { test: "error" } },
  decorators: [(Story) => <PopoverSurface>{Story()}</PopoverSurface>],
} satisfies Meta<typeof BackgroundActivityPanel>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Empty: Story = {};

export const SubagentsOnly: Story = {
  args: { subagents: [...RUNNING_SUBAGENTS, ...FINISHED_SUBAGENTS] },
};

export const ProcessesOnly: Story = {
  args: { processes: RUNNING_PROCESSES },
};

export const SubagentsAndProcesses: Story = {
  args: { subagents: RUNNING_SUBAGENTS, processes: [...RUNNING_PROCESSES, ...FINISHED_PROCESSES] },
};

export const AllFinished: Story = {
  args: { subagents: FINISHED_SUBAGENTS, processes: FINISHED_PROCESSES },
};

export const ProgramsLeftRunning: Story = {
  args: { subagents: RUNNING_SUBAGENTS, processes: RUNNING_PROCESSES, programs: PROGRAMS },
};

function helper(
  id: string,
  title: string,
  status: ConversationSubagent["status"],
  secondsAgo: number,
  extra: Partial<ConversationSubagent> = {},
): ConversationSubagent {
  const running = status === "running";
  return {
    id,
    title,
    agentType: "general-purpose",
    prompt: `${title}. Keep the answer short and name each file.`,
    status,
    startedAt: at(secondsAgo),
    endedAt: running ? null : at(Math.max(0, secondsAgo - 70)),
    steps: [],
    error: null,
    ...extra,
  };
}

const TREE_SUBAGENTS: ConversationSubagent[] = [
  helper("live", "Fix iPhone Live Activity updates", "running", 530, {
    model: "claude-sonnet-5-5",
    effort: "medium",
    taskId: "task-live",
    steps: [{ id: "live:0", kind: "text", text: "Two helpers read the docs and write the tests." }],
  }),
  helper("docs", "Read the ActivityKit docs", "completed", 480, {
    parentId: "live",
    model: "claude-haiku-5-5",
    taskId: "task-docs",
    steps: [
      { id: "docs:0", kind: "web", text: "developer.apple.com/documentation/activitykit" },
      { id: "docs:1", kind: "text", text: "An update needs a fresh push token every 8 h." },
    ],
  }),
  helper("tests", "Write widget tests", "running", 450, {
    parentId: "live",
    model: "claude-sonnet-5-5",
    effort: "max",
    taskId: "task-tests",
    prompt:
      "Write tests for the Live Activity update path. Cover start, update and end. Use the mock client in tests/support. Do not change app code.",
    steps: [
      { id: "tests:0", kind: "read", text: "Tests/LiveActivityTests.swift" },
      { id: "tests:1", kind: "search", text: "ActivityKitMock" },
      { id: "tests:2", kind: "edit", text: "Tests/LiveActivityUpdateTests.swift" },
      { id: "tests:3", kind: "command", text: "cargo test -p codebot-live" },
      { id: "tests:4", kind: "text", text: "2 of 3 tests pass. Checking the flaky one." },
    ],
  }),
  helper("flaky", "Run the flaky test 3 times", "running", 70, {
    parentId: "tests",
    model: "claude-haiku-5-5",
    taskId: "task-flaky",
    steps: [{ id: "flaky:0", kind: "command", text: "cargo test live_activity_end -- --nocapture" }],
  }),
  helper("mini", "Why the MacBook cannot reach the Mac mini", "completed", 130, {
    model: "claude-haiku-5-5",
    steps: [{ id: "mini:0", kind: "text", text: "The Mac mini sleeps after 10 minutes." }],
  }),
  helper("invite", "Simple invite inside the group chat", "failed", 65, {
    model: "claude-sonnet-5-5",
    effort: "xhigh",
    error: "Test invite_roundtrip failed: the guest never joins.",
  }),
  helper("invite-a", "Write the invite test", "failed", 60, { parentId: "invite", error: "The test did not compile." }),
  helper("invite-b", "Read the join route", "completed", 55, { parentId: "invite" }),
  helper("push", "Turn on iPhone push on server", "stopped", 180, { model: "claude-sonnet-5-5", effort: "low" }),
  helper("push-a", "Check the push key", "stopped", 170, { parentId: "push" }),
];

const MANY_SUBAGENTS: ConversationSubagent[] = Array.from({ length: 16 }, (_, index) =>
  helper(
    `many-${index}`,
    index % 5 === 4
      ? "A very long name that goes on and on to prove that the row does not break the layout of the popup window"
      : `Check module ${index + 1} of the release`,
    index % 4 === 3 ? "completed" : "running",
    300 - index * 10,
    {
      model: index % 3 === 0 ? "claude-haiku-5-5" : "claude-sonnet-5-5",
      ...(index % 2 === 1 ? { parentId: `many-${index - 1}` } : {}),
      steps: [{ id: `many-${index}:0`, kind: "read", text: `crates/module-${index}/src/lib.rs` }],
    },
  ),
);

const noop = async () => undefined;

export const Tree: Story = {
  args: {
    subagents: TREE_SUBAGENTS,
    processes: RUNNING_PROCESSES,
    onStopSubagents: noop,
    readTranscript: async () => ({ task: null, steps: [], answer: null, omitted: 0, partial: false }),
  },
};

export const OneSubagent: Story = {
  args: { subagents: RUNNING_SUBAGENTS.map((subagent) => ({ ...subagent, model: "claude-haiku-5-5", effort: "max" })) },
};

export const SixteenSubagents: Story = {
  args: { subagents: MANY_SUBAGENTS, processes: RUNNING_PROCESSES, onStopSubagents: noop },
};

/** A chat of a joined server: its cards have the model and no task ID, so there is no stop and no transcript. */
export const JoinedServer: Story = {
  args: {
    subagents: [
      helper("live", "Remote control in its own window", "running", 43, {
        model: "claude-sonnet-5-6",
        effort: "medium",
        steps: [{ id: "live:0", kind: "command", text: "cargo check -p codebot-remote" }],
      }),
      helper("child", "Read the window code", "running", 30, {
        model: "claude-haiku-5-5",
        parentId: "live",
        steps: [{ id: "child:0", kind: "read", text: "crates/tauri-shell/src/windows.rs" }],
      }),
      helper("done", "Study the keyboard shortcuts", "completed", 2_061),
    ],
    programs: PROGRAMS,
  },
};

export const TranscriptOfOneHelper: Story = {
  args: {
    subagents: TREE_SUBAGENTS,
    onStopSubagents: noop,
    readTranscript: async () => ({
      task: "Write tests for the Live Activity update path. Cover start, update and end.",
      steps: [
        { id: "t:0", kind: "read", text: "Tests/LiveActivityTests.swift" },
        { id: "t:1", kind: "search", text: "ActivityKitMock" },
        { id: "t:2", kind: "edit", text: "Tests/LiveActivityUpdateTests.swift" },
        { id: "t:3", kind: "command", text: "cargo test -p codebot-live" },
        { id: "t:4", kind: "text", text: "2 of 3 tests pass. Checking the flaky one." },
      ],
      answer: null,
      omitted: 12,
      partial: false,
    }),
  },
};
