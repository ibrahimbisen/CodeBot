// Records the verdicts of the real input checks of the overlay channels (packages/contracts/src: ipc-browser-dock.ts,
// ipc-dynamic-island.ts, ipc-agent-dock.ts) for their Rust ports in crates/tauri-shell/src/overlays (checks.rs,
// browser_dock.rs, contract.rs). For each valid sample, every node of it is changed in many ways, one change at a
// time, and the verdict of the check is written down; the Rust test makes the same changes and compares.
// Run from the repository root: node node_modules/tsx/dist/cli.mjs crates/tauri-shell/tools/record-overlay-checks.ts
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { INPUT_LIMITS } from "../../../packages/contracts/src/input-limits";
import { isAgentDockAction, isAgentDockPresentation } from "../../../packages/contracts/src/ipc-agent-dock";
import {
  isBrowserDockAction,
  isBrowserDockFrame,
  isBrowserDockPresentation,
} from "../../../packages/contracts/src/ipc-browser-dock";
import { isDynamicIslandAction, isDynamicIslandPresentation } from "../../../packages/contracts/src/ipc-dynamic-island";

type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
type Path = Array<string | number>;
type Operation =
  | { op: "delete" }
  | { op: "set"; value: Json }
  | { op: "text"; count: number; unit: string }
  | { op: "fill"; count: number }
  | { op: "extra" };

const OUTPUT = join(import.meta.dirname, "../src/overlays/fixtures/overlay-checks.json");

// Shared parts.
const attachment = {
  id: "att1",
  name: "a.png",
  size: 10,
  kind: "image",
  mimeType: "image/png",
  previewKind: "image",
  previewUrl: null,
};
const approval = {
  requestId: 7,
  agentId: "agent-1",
  threadId: "th1",
  turnId: "t1",
  kind: "permissions",
  command: "ls",
  cwd: "/tmp",
  reason: null,
  grantRoot: null,
  permissions: { fileSystem: { read: ["/a"], write: [] }, network: true },
};
const question = {
  id: "q1",
  header: "Pick",
  question: "Which one?",
  detail: "More",
  isSecret: false,
  options: [{ label: "A", description: "first" }],
  multiSelect: true,
};
const takeover = {
  requestId: "req-1",
  agentId: "agent-1",
  threadId: "th1",
  turnId: "t1",
  tabId: "tab1",
  secret: { method: "otp", digits: 6, origin: "https://example.com", requiresReload: true },
  reason: "sign-in-blocked",
  vaultSkip: "no-secret",
};

// The browser dock.
const dockAgent = {
  id: "agent-1",
  name: "Ada",
  title: "Research",
  description: "Finds sources.",
  avatarSeed: "ada",
  avatarHue: 185,
  avatarUrl: null,
};
const delivery = {
  id: "d1",
  messageId: "m1",
  recipientAgentId: "agent-1",
  sender: { kind: "user" },
  text: "hello",
  attachments: [attachment],
  replyToMessageId: null,
  status: "queued",
  position: 1,
  turnId: null,
  error: null,
  createdAt: "2026-12-10T00:00:00.000Z",
  editing: false,
  expectsReply: true,
  steerFallback: "steer-failed",
};
const browserDock = {
  agent: dockAgent,
  agents: [dockAgent, { ...dockAgent, id: "agent-2", avatarHue: null, avatarUrl: "https://example.com/a.png" }],
  skills: [
    {
      skillId: "s1",
      slug: "s1",
      name: "Skill",
      state: "installed",
      enabled: true,
      origin: "local",
      description: "Does things",
    },
  ],
  mcpServers: [
    { id: "mcp1", name: "Files", enabled: true, transport: "stdio", command: "node", args: ["server.js"], url: "" },
  ],
  draft: { text: "draft", revision: 3 },
  focusRequest: 2,
  sendShortcut: "enter",
  working: true,
  deliveries: [
    delivery,
    {
      ...delivery,
      id: "d2",
      sender: { kind: "routine", routineId: "r1", runId: "run1", routineName: "Daily", scheduledFor: "today" },
      attachments: [],
      status: "running",
      position: null,
      turnId: "t1",
      error: "failed once",
      replyToMessageId: "m0",
    },
    { ...delivery, id: "d3", sender: { kind: "agent", agentId: "agent-2" }, attachments: [] },
  ],
  hold: { reason: "channel-task", channelId: "c1", channelName: "General", agentId: "agent-1" },
  editingDeliveryId: null,
  canSteer: true,
  steerSupported: true,
  canRunAsTask: false,
  island: { kind: "activity", control: "agent", label: "Reading" },
  handoffPending: false,
  canHandoff: true,
};

// The Dynamic Island.
const identity = {
  id: "agent-1",
  name: "Ada",
  avatarSeed: "ada",
  avatarHue: 185,
  avatarColor: "#a1b2c3",
  avatarUrl: null,
};
const identity2 = { id: "agent-2", name: "Bo", avatarSeed: "bo", avatarHue: null, avatarUrl: "https://example.com/b.png" };
const islandQuestion = {
  id: "q1",
  header: "Pick",
  question: "Which one?",
  detail: "More",
  isSecret: false,
  options: [{ label: "A", description: "first" }],
};
const promptItem = {
  requestId: "p1",
  agent: identity,
  title: "Question",
  detail: null,
  questions: [islandQuestion, { id: "q2", header: "Name", question: "Who?", isSecret: true, options: null }],
};
const approvalItem = {
  requestId: 7,
  agent: identity2,
  title: "Run a command",
  detail: "ls",
  truncated: false,
  approval: {
    kind: "permissions",
    command: "ls",
    cwd: "/tmp",
    reason: null,
    grantRoot: null,
    permissions: { fileSystem: { read: ["/a"], write: [] }, network: true },
  },
};
const takeoverItem = { requestId: "t1", agent: identity, title: "Sign in", detail: null };
const failureItem = { turnId: "turn-1", agent: identity, title: "Failed", detail: "boom" };
const messageItem = { agent: identity, messageId: "m1", text: "hello", createdAt: "2026-12-10T00:00:00.000Z" };
const workingItem = { agent: identity, task: "Reading", turnId: "turn-1" };
const board = {
  attention: [
    { serverId: "local", since: "now", mode: "question", item: promptItem },
    { serverId: "local", since: null, mode: "approval", item: approvalItem },
    { serverId: "s2", since: null, mode: "takeover", item: takeoverItem },
    { serverId: "local", since: null, mode: "failed", item: failureItem },
  ],
  working: [{ ...workingItem, serverId: "local", startedAt: "then", subagents: 1, background: 0 }],
  replies: [{ ...messageItem, serverId: "local", unreadCount: 2 }],
  finished: [{ serverId: "local", agent: identity2, finishedAt: "later" }],
};
const serverNames = {
  show: "all",
  servers: [
    { id: "local", name: "Home", logoUrl: null, appearance: null },
    { id: "s2", name: "Studio", logoUrl: "https://example.com/s.png", appearance: { shape: "cercle", color: "#a1b2c3" } },
  ],
};
const islands: Json[] = [
  {
    serverId: "local",
    mode: "working",
    working: [
      { ...workingItem, agent: { ...identity, project: "Website" } },
      { agent: identity2, task: "Writing", turnId: null },
    ],
    board,
    serverNames,
  },
  { serverId: "local", mode: "idle" },
  { serverId: "local", mode: "message", unreadCount: 2, message: messageItem },
  { serverId: "local", mode: "question", item: promptItem, remainingCount: 0 },
  { serverId: "local", mode: "approval", item: approvalItem, remainingCount: 3 },
  { serverId: "local", mode: "takeover", item: takeoverItem },
  { serverId: "local", mode: "failed", item: failureItem },
];
const ids = { serverId: "local", agentId: "agent-1" };
const islandActions: Json[] = [
  { type: "open-app" },
  { type: "open-agent", ...ids },
  { type: "open-message", ...ids, messageId: "m1" },
  { type: "send-message", ...ids, text: "hi", clientMessageId: "c1" },
  { type: "stop-agent", ...ids, turnId: "turn-1" },
  { type: "open-failure", ...ids, turnId: "turn-1" },
  { type: "dismiss-failure", ...ids, turnId: "turn-1" },
  { type: "review-attention", ...ids, requestId: 5 },
  { type: "open-browser-takeover", ...ids, tabId: "tab1" },
  { type: "answer-prompt", ...ids, requestId: "r1", answers: { q1: ["yes"], q2: ["no"] } },
  { type: "respond-approval", ...ids, requestId: 3, decision: "decline" },
];

// The agent dock.
const agent = {
  id: "agent-1",
  name: "Ada",
  title: "Research",
  description: "Finds sources.",
  avatarSeed: "ada",
  avatarHue: 185,
  avatarColor: "#a1b2c3",
  avatarUrl: null,
  chatColor: "#112233",
  confirmModel: "gpt-5",
};
const agent2 = {
  id: "agent-2",
  name: "Bo",
  title: "",
  description: "",
  avatarSeed: "bo",
  avatarHue: null,
  avatarColor: null,
  avatarUrl: "https://example.com/b.png",
};
const channel = {
  id: "ch1",
  name: "General",
  title: "Team",
  members: ["agent-1", "agent-2"],
  icon: { name: "rocket", hue: 200 },
  imageUrl: null,
};
const channel2 = { ...channel, id: "ch2", icon: null, imageUrl: "https://example.com/c.png" };
const chat = {
  seat: { kind: "agent", id: "agent-1" },
  thread: { taskId: "task-1", title: "Fix" },
  threads: {
    activeId: "task-1",
    threads: [
      { id: "task-1", title: "Fix", updatedAt: "now", status: { kind: "waiting", reason: "approval" }, unread: 0 },
      { id: "task-2", title: "", updatedAt: "", status: { kind: "idle" }, unread: 2 },
    ],
  },
  messages: [
    {
      id: "m1",
      author: "agent",
      senderAgentId: "agent-1",
      senderMember: null,
      kind: "text",
      body: "hello",
      attachments: [attachment],
      visual: true,
    },
    {
      id: "m2",
      author: "you",
      senderAgentId: null,
      senderMember: { id: "u1", name: "Me" },
      kind: "error",
      body: "",
      attachments: [],
    },
  ],
  working: true,
  wait: "question",
  approval: { approval, attempt: 0, cut: false },
  prompt: { requestId: "p1", agentId: "agent-1", threadId: null, turnId: "turn-1", questions: [question], attempt: 1 },
  takeover: {
    request: takeover,
    page: { title: "Login", origin: "https://example.com" },
    agentName: "Ada",
    vault: { server: "Vault", blocked: "role" },
    attempt: 0,
  },
  usageLimit: {
    agentId: "agent-1",
    provider: "claude",
    model: "opus",
    agentName: null,
    resetsAt: 1_700_000_000_000,
    options: [
      {
        key: "k1",
        choice: { provider: "codex", model: "gpt-5.1", providerAccountId: "default" },
        model: "GPT",
        account: null,
        state: "ready",
      },
    ],
    rememberable: true,
    attempt: 0,
  },
};
const channelChat = {
  seat: { kind: "channel", id: "ch1" },
  thread: null,
  threads: null,
  messages: [],
  working: false,
  wait: null,
  approval: null,
  prompt: null,
  takeover: {
    request: { requestId: 3, agentId: "agent-2", threadId: "th2", turnId: "t2", tabId: "tab2" },
    page: null,
    agentName: "Bo",
    vault: { server: null },
    attempt: 2,
  },
  usageLimit: null,
};
const dock = {
  serverId: "local",
  display: { kind: "display", id: 2 },
  edge: "right",
  autoHide: false,
  edgeStrip: true,
  sizePercent: 100,
  offsets: [
    { displayId: 1, offset: 0.5, bounds: { x: -1440, y: 0, width: 1440, height: 900 } },
    { displayId: 2, offset: 0 },
  ],
  seats: [
    {
      kind: "agent",
      agent,
      mood: "working",
      state: { kind: "waiting", reason: "question", detail: "Which?" },
      temporary: false,
    },
    { kind: "agent", agent: agent2, mood: "idle", state: null, temporary: true },
    { kind: "channel", channel, state: { kind: "unread", count: 3 }, temporary: false },
  ],
  available: [agent2],
  availableChannels: [channel2],
  agents: [agent, agent2],
  chats: [chat, { ...chat, seat: { kind: "agent", id: "agent-2" } }, channelChat],
  results: [{ id: "r1", agentId: "agent-1", kind: "file", label: "a.ts", at: 1_700_000_000_000 }],
};
const docks: Json[] = [
  dock,
  {
    ...dock,
    display: { kind: "window" },
    seats: [
      { kind: "agent", agent, mood: "failed", state: { kind: "working" }, temporary: false },
      { kind: "agent", agent, mood: "asleep", state: { kind: "responded" }, temporary: false },
      { kind: "agent", agent, mood: "waiting", state: { kind: "routine", phase: "queued", count: 1 }, temporary: false },
      { kind: "channel", channel: channel2, state: { kind: "limited", resetsAt: 5 }, temporary: true },
      { kind: "agent", agent, mood: "connecting", state: { kind: "limited", resetsAt: null }, temporary: false },
    ],
  },
  {
    ...dock,
    display: { kind: "primary" },
    saved: [
      { kind: "agent", id: "agent-1" },
      { kind: "channel", id: "ch1" },
    ],
    ownSenderIds: ["member-1"],
  },
  { ...dock, saved: null },
  { ...dock, display: { kind: "all" } },
];
const dockIds = { serverId: "local", agentId: "agent-1" };
const dockActions: Json[] = [
  { type: "open-link", url: "https://example.com" },
  { type: "open-settings" },
  { type: "hide" },
  { type: "open-chat", serverId: "local", seat: { kind: "agent", id: "agent-1" } },
  { type: "open-chat", serverId: "local", seat: null },
  { type: "add", serverId: "local", seat: { kind: "channel", id: "ch1" } },
  { type: "remove", serverId: "local", seat: { kind: "agent", id: "agent-1" } },
  { type: "set-seats", serverId: "local", seats: [{ kind: "agent", id: "agent-1" }] },
  { type: "move", serverId: "local", seat: { kind: "agent", id: "agent-1" }, before: { kind: "agent", id: "agent-2" } },
  { type: "move", serverId: "local", seat: { kind: "channel", id: "ch1" }, before: null },
  { type: "open-agent", ...dockIds, confirmModel: true },
  { type: "open-window", ...dockIds },
  { type: "new-thread", ...dockIds },
  { type: "open-thread", ...dockIds, threadId: "t1", started: true },
  { type: "start-thread", ...dockIds, text: "go", clientMessageId: "c1" },
  { type: "open-browser-takeover", ...dockIds, tabId: "tab1" },
  { type: "open-channel", serverId: "local", channelId: "ch1", confirmAgentIds: ["agent-1"] },
  { type: "respond-approval", ...dockIds, requestId: "r1", decision: "accept" },
  { type: "answer-prompt", ...dockIds, threadId: null, requestId: 4, answers: { q1: ["a"] } },
  { type: "respond-takeover", ...dockIds, threadId: "t1", requestId: "r2", decision: "complete" },
  { type: "usage-limit-send", ...dockIds, optionKey: "k1", remember: false },
  { type: "usage-limit-wait", ...dockIds },
  { type: "send", serverId: "local", seat: { kind: "agent", id: "agent-1" }, taskId: "task-1", text: "hi", clientMessageId: "c2" },
  { type: "send", serverId: "local", seat: { kind: "channel", id: "ch1" }, text: "hi all", clientMessageId: "c3" },
];

// The changes tried at each node of a sample, in this order (the Rust test builds the same list from these constants,
// written to the fixture): delete (not at the root), each scalar; for a text each text case and each special text;
// for a number each number; for a list each fill size; for a record one extra key.
const SCALARS: Json[] = [null, true, false, 0, -1, 1, 1.5, -0.5, 1e300, "", "x", "agent-1", [], {}];
const LIMITS = [
  4, 12, 40, 64, 80, 120, 128, 160, 180, 200, 240, 255, 400, 500, 600, 2000, 2048, 4096, 8192, 16384, 20000,
];
const TEXT_CASES: Array<[string, number]> = [
  ...[1, ...LIMITS.flatMap((limit) => [limit, limit + 1]), INPUT_LIMITS.messageText, INPUT_LIMITS.messageText + 1].map(
    (count): [string, number] => ["a", count],
  ),
  ...[60, 61, 64, 65, 80, 81, 100, 101, 120, 121, 128, 129, 160, 161, 300, 301].map((count): [string, number] => [
    "é",
    count,
  ]),
  ...[30, 31, 32, 33, 40, 41, 60, 61, 64, 65, 80, 81, 90, 91].map((count): [string, number] => ["😀", count]),
];
const SPECIAL_TEXTS = [
  "UPPER",
  "a b",
  " ",
  " \n\t",
  "﻿",
  "\u0085",
  " x",
  "http://example.com",
  "https://example.com/",
  "https://EXAMPLE.com",
  "https://example.com:443",
  "https://example.com:8443",
  "https://bücher.de",
  "https://xn--bcher-kva.de",
  "https://user@example.com",
  "my-provider",
  "9provider",
  "claude",
  "codex",
  "#a1b2c3",
  "#A1B2C3",
  "#a1b2c",
  "default",
  "a0123456789abcdef",
  "a0123456789ABCDEF",
  "gpt-5.1",
  "x/y[1],=-:z",
  "-lead",
  "my model",
  "ab\n",
  "rocket-1",
];
const NUMBERS: Json[] = [
  -100001, -100000, -16385, -16384, -1, 0, 0.5, 3, 4, 12, 13, 64, 64.5, 65, 69, 70, 140, 141, 185, 186, 245, 359, 360,
  10000, 10001, 16384, 16384.5, 16385, 100000, 100001, 9007199254740991, 9007199254740992, 1e16,
];
const FILL_SIZES = [0, 1, 3, 4, 5, 6, 8, 9, 10, 11, 16, 17, 24, 25, 32, 33, 50, 51, 60, 61, 64, 65, 100, 101, 200, 201, 500, 501];

function operations(value: Json, root: boolean): Operation[] {
  const out: Operation[] = [];
  if (!root) out.push({ op: "delete" });
  for (const scalar of SCALARS) out.push({ op: "set", value: scalar });
  if (typeof value === "string") {
    for (const [unit, count] of TEXT_CASES) out.push({ op: "text", count, unit });
    for (const text of SPECIAL_TEXTS) out.push({ op: "set", value: text });
  }
  if (typeof value === "number") for (const number of NUMBERS) out.push({ op: "set", value: number });
  if (Array.isArray(value)) {
    if (value.length > 0) for (const count of FILL_SIZES) out.push({ op: "fill", count });
  } else if (value !== null && typeof value === "object") {
    out.push({ op: "extra" });
  }
  return out;
}

function apply(base: Json, path: Path, change: Operation): unknown {
  if (path.length === 0 && change.op === "set") return change.value;
  const root = { value: structuredClone(base) } as Record<string | number, unknown>;
  const full: Path = ["value", ...path];
  let parent: unknown = root;
  for (const key of full.slice(0, -1)) parent = (parent as Record<string | number, unknown>)[key];
  const last = full[full.length - 1] as string | number;
  const target = parent as Record<string | number, unknown>;
  switch (change.op) {
    case "delete":
      if (Array.isArray(target)) target.splice(Number(last), 1);
      else delete target[last];
      break;
    case "set":
      target[last] = change.value;
      break;
    case "text":
      target[last] = change.unit.repeat(change.count);
      break;
    case "fill": {
      const list = target[last] as unknown[];
      target[last] = Array.from({ length: change.count }, () => structuredClone(list[0]));
      break;
    }
    case "extra":
      (target[last] as Record<string, unknown>).extraKey = 1;
      break;
  }
  return root.value;
}

interface Entry {
  check: string;
  base: number;
  path: Path;
  verdicts: string;
}

function walk(value: Json, path: Path, visit: (value: Json, path: Path) => void): void {
  visit(value, path);
  if (Array.isArray(value)) value.forEach((item, index) => walk(item, [...path, index], visit));
  else if (value !== null && typeof value === "object") {
    for (const [key, child] of Object.entries(value)) walk(child, [...path, key], visit);
  }
}

interface Check {
  test: (value: unknown) => boolean;
  samples: Json[];
  /** The first sample is changed everywhere; the others only where this says (where they differ). */
  only?: (path: Path) => boolean;
}

const checks: Record<string, Check> = {
  "browser-dock-presentation": {
    test: isBrowserDockPresentation,
    samples: [
      browserDock,
      { ...browserDock, island: { kind: "activity", control: "user" }, hold: { reason: "sign-in", provider: "claude" } },
      { ...browserDock, island: { kind: "secret", request: takeover }, hold: null, editingDeliveryId: "d1" },
      {
        ...browserDock,
        island: {
          kind: "prompt",
          requestId: "p1",
          questions: [question, { ...question, id: "q2", options: null }],
          attempt: 0,
        },
        hold: { reason: "provider-restart", provider: "my-provider" },
      },
      { ...browserDock, island: { kind: "approval", approval, attempt: 1 } },
      { ...browserDock, island: { kind: "reply", id: "rep1", body: "Done", question: true, answerInChat: false } },
      { ...browserDock, island: { kind: "reply", id: "rep2", body: "Done" }, sendShortcut: "meta-enter" },
      { ...browserDock, island: null, sendShortcut: "ctrl-enter" },
    ],
    only: (path) =>
      path.length === 0 || ["island", "hold", "sendShortcut", "editingDeliveryId"].includes(String(path[0])),
  },
  "browser-dock-action": {
    test: isBrowserDockAction,
    samples: [
      { type: "value-change", text: "hi" },
      { type: "send", text: "hi" },
      { type: "stop" },
      { type: "steer", deliveryId: "d1" },
      { type: "run-as-task", deliveryId: "d1" },
      { type: "cancel", deliveryId: "d1" },
      { type: "edit", deliveryId: "d1" },
      { type: "cancel-edit" },
      { type: "reorder", deliveryIds: ["d1", "d2"] },
      { type: "handoff" },
      { type: "dismiss-reply", id: "rep1" },
      { type: "answer-prompt", requestId: 3, answers: { q1: ["A", "B"], q2: [] } },
      { type: "respond-approval", requestId: "r1", decision: "accept" },
      { type: "open-chat" },
      { type: "select-agent", agentId: "agent-2" },
      { type: "open-link", url: "https://example.com" },
    ],
  },
  "browser-dock-frame": {
    test: isBrowserDockFrame,
    samples: [
      {
        seq: 4,
        height: 160.5,
        glass: [{ left: -10, bottom: 0, width: 300, height: 48, radius: 24, blur: 20 }],
        anchor: { width: 688 },
      },
      { seq: 0, height: 0, glass: [] },
    ],
  },
  "island-presentation": {
    test: isDynamicIslandPresentation,
    samples: islands,
    only: (path) => path[0] !== "board" && path[0] !== "serverNames",
  },
  "island-action": { test: isDynamicIslandAction, samples: islandActions },
  "dock-presentation": {
    test: isAgentDockPresentation,
    samples: docks,
    only: (path) => path.length === 0 || path[0] === "display" || path[0] === "seats",
  },
  "dock-action": { test: isAgentDockAction, samples: dockActions },
};

const entries: Entry[] = [];
const samples: Record<string, Json[]> = {};
for (const [name, { test, samples: list, only }] of Object.entries(checks)) {
  samples[name] = list;
  list.forEach((base, index) => {
    if (!test(base)) throw new Error(`sample ${name} ${index} is not valid`);
    walk(base, [], (value, path) => {
      if (index > 0 && only && !only(path)) return;
      const verdicts = operations(value, path.length === 0)
        .map((change) => (test(apply(base, path, change)) ? "1" : "0"))
        .join("");
      entries.push({ check: name, base: index, path, verdicts });
    });
  });
}
const constants = {
  scalars: SCALARS,
  textCases: TEXT_CASES,
  specialTexts: SPECIAL_TEXTS,
  numbers: NUMBERS,
  fillSizes: FILL_SIZES,
};
writeFileSync(OUTPUT, `${JSON.stringify({ constants, samples, entries })}\n`);
const total = entries.reduce((sum, entry) => sum + entry.verdicts.length, 0);
const valid = entries.reduce((sum, entry) => sum + entry.verdicts.replaceAll("0", "").length, 0);
console.log(`${entries.length} nodes, ${total} cases (${valid} valid) -> ${OUTPUT}`);
