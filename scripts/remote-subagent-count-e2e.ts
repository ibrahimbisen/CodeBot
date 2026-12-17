import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import type { AgentRuntimeSnapshot, AgentTask, ConversationSubagent } from "@codebot/contracts/ipc";
import { AGENT_SUBAGENT_TURNS_CAPABILITY } from "@codebot/contracts/team-protocol/agent-subagent-turns-v1";
import { teamCapabilitiesForProtocol } from "@codebot/contracts/team-protocol/current";
import {
  decodeTeamProtocolV8BaseCurrentEvent,
  encodeTeamProtocolV8BaseCurrentEvent,
} from "@codebot/contracts/team-protocol/v8-base-adapter";
import { TEAM_PROTOCOL_V9 } from "@codebot/contracts/team-protocol/v9";
import { TEAM_PROTOCOL_V10 } from "@codebot/contracts/team-protocol/v10";
import { backgroundSubagents, threadsToRead } from "../src/renderer/src/features/agents/background-activity";
import {
  conversationSubagentCount,
  type RunningSubagentsInput,
  reportedThreadCounts,
  runningSubagentCounts,
} from "../src/renderer/src/features/agents/running-subagents";
import { backgroundWorkKey } from "../src/renderer/src/features/conversation/background-work-key";

const OUT = resolve(import.meta.dirname, "../.codebot-build/remote-subagent-count-e2e");
const AGENT_ID = "agent-1";
const MAIN_THREAD = "main-thread";
const STARTED = "2026-12-16T17:40:00.000Z";

const card = (id: string, status: ConversationSubagent["status"] = "running"): ConversationSubagent => ({
  id,
  title: id,
  agentType: null,
  prompt: null,
  status,
  startedAt: STARTED,
  endedAt: status === "running" ? null : STARTED,
  steps: [],
  error: null,
  background: true,
});

const thread = (id: string, state: AgentTask["state"]): AgentTask => ({
  id,
  agentId: AGENT_ID,
  threadId: `${id}-thread`,
  origin: "user",
  title: id,
  state,
  outcome: null,
  hold: null,
  activeTurnId: state === "running" ? `${id}-turn` : null,
  progress: null,
  error: null,
  queuedMessages: [],
  createdAt: STARTED,
  updatedAt: STARTED,
  closedAt: state === "closed" ? STARTED : null,
});

const hostSnapshot = (counts: Record<string, number>, work: "turn" | "background" | "none"): AgentRuntimeSnapshot => ({
  agents: [],
  activeTurns: work === "turn" ? [{ agentId: AGENT_ID, threadId: MAIN_THREAD, turnId: "turn-1" }] : [],
  work: [],
  latestMessages: [],
  attentionComplete: true,
  pendingPrompts: [],
  pendingApprovals: [],
  pendingBrowserTakeovers: [],
  failedTurns: [],
  subagentTurns:
    Object.keys(counts).length > 0
      ? [
          {
            agentId: AGENT_ID,
            turnId: "turn-1",
            running: Object.values(counts).reduce((sum, count) => sum + count, 0),
            since: 1,
            threads: Object.entries(counts).map(([threadId, running]) => ({ threadId, running })),
          },
        ]
      : [],
  backgroundWork: work === "background" ? [{ agentId: AGENT_ID, taskId: null, since: 1 }] : [],
});

function onJoinedServer(snapshot: AgentRuntimeSnapshot, host: "new" | "old"): AgentRuntimeSnapshot {
  const wire = encodeTeamProtocolV8BaseCurrentEvent(
    { type: "runtime-snapshot", snapshot },
    { backgroundWork: true, subagentTurns: host === "new" },
  );
  assert.ok(wire, "The host did not encode the snapshot.");
  const decoded = decodeTeamProtocolV8BaseCurrentEvent(JSON.parse(wire));
  assert.ok(decoded.kind === "known" && decoded.event.type === "runtime-snapshot", "The client refused the snapshot.");
  return decoded.event.snapshot;
}

interface Client {
  main: ConversationSubagent[];
  side?: Record<string, ConversationSubagent[]>;
  threads?: AgentTask[];
}

function inputOf(snapshot: AgentRuntimeSnapshot, client: Client): RunningSubagentsInput {
  const turns = snapshot.subagentTurns;
  return {
    subagentTurns: turns && Object.fromEntries(turns.map((turn) => [turn.agentId, turn.turnId])),
    reported: Object.fromEntries(
      (turns ?? []).flatMap(({ agentId, running }) => (running === undefined ? [] : [[agentId, running]])),
    ),
    reportedThreads: reportedThreadCounts(turns),
    activeTurns: Object.fromEntries(snapshot.activeTurns.map((turn) => [turn.agentId, turn.turnId])),
    backgroundWork: Object.fromEntries(
      (snapshot.backgroundWork ?? []).map((work) => [backgroundWorkKey(work.agentId, work.taskId), work.since]),
    ),
    lists: (_agentId, taskId) => {
      if (taskId === null) return [client.main];
      if (taskId !== undefined) return [client.side?.[taskId]];
      return [client.main, ...Object.values(client.side ?? {})];
    },
    tasks: () => client.threads,
  };
}

function badge(snapshot: AgentRuntimeSnapshot, client: Client): number {
  return runningSubagentCounts(inputOf(snapshot, client), [AGENT_ID])[AGENT_ID] ?? 0;
}

function tabs(snapshot: AgentRuntimeSnapshot, client: Client): Record<string, number> {
  const input = inputOf(snapshot, client);
  const count = (threadId: string, taskId: string | null) =>
    conversationSubagentCount(input, AGENT_ID, { threadId, taskId }) ?? 0;
  return {
    main: count(MAIN_THREAD, null),
    ...Object.fromEntries((client.threads ?? []).map((task) => [task.id, count(task.threadId, task.id)])),
    sidebar: badge(snapshot, client),
  };
}

const listed = (snapshot: AgentRuntimeSnapshot, client: Client) =>
  backgroundSubagents(inputOf(snapshot, client).lists(AGENT_ID)).filter(({ status }) => status === "running").length;

const main = [card("a"), card("b"), card("c"), card("done", "completed")];
const side = { side: [card("d"), card("e")] };
const threeAndThread: Client = { main, threads: [thread("working", "running")] };
const fiveInTwoChats: Client = { main, side, threads: [thread("side", "idle")] };
const mainChatOnly: Client = { main, threads: [thread("side", "idle")] };
const threeInMain = hostSnapshot({ [MAIN_THREAD]: 3 }, "turn");
const threeAndTwo = hostSnapshot({ [MAIN_THREAD]: 3, "side-thread": 2 }, "background");
const nothing = hostSnapshot({}, "none");

const twoAndThree = hostSnapshot({ [MAIN_THREAD]: 2, "side-thread": 3 }, "turn");
const twoLeft = hostSnapshot({ [MAIN_THREAD]: 2 }, "turn");
const sideRuns: Client = {
  main: [card("a"), card("b")],
  side: { side: [card("d"), card("e"), card("f")] },
  threads: [thread("side", "running")],
};
const sideNotOpen: Client = { main: [card("a"), card("b")], threads: [thread("side", "running")] };
const sideFinished: Client = {
  main: [card("a"), card("b")],
  side: { side: ["d", "e", "f"].map((id) => card(id, "completed")) },
  threads: [thread("side", "idle")],
};

const actual = {
  threeAndThread: {
    host: badge(threeInMain, threeAndThread),
    newServer: badge(onJoinedServer(threeInMain, "new"), threeAndThread),
    oldServer: badge(onJoinedServer(threeInMain, "old"), threeAndThread),
    popover: listed(threeInMain, threeAndThread),
  },
  fiveInTwoChats: {
    host: badge(threeAndTwo, fiveInTwoChats),
    newServer: badge(onJoinedServer(threeAndTwo, "new"), mainChatOnly),
    oldServerAllLoaded: badge(onJoinedServer(threeAndTwo, "old"), fiveInTwoChats),
    popover: listed(threeAndTwo, fiveInTwoChats),
  },
  staleCard: {
    newServer: badge(onJoinedServer(nothing, "new"), mainChatOnly),
    oldServer: badge(onJoinedServer(nothing, "old"), mainChatOnly),
  },
  perThread: {
    host: tabs(twoAndThree, sideRuns),
    newServer: tabs(onJoinedServer(twoAndThree, "new"), sideRuns),
    newServerThreadNotOpen: tabs(onJoinedServer(twoAndThree, "new"), sideNotOpen),
    oldServer: tabs(onJoinedServer(twoAndThree, "old"), sideRuns),
    popover: listed(twoAndThree, sideRuns),
  },
  threadWithoutSubagents: {
    host: tabs(threeInMain, threeAndThread),
    newServer: tabs(onJoinedServer(threeInMain, "new"), threeAndThread),
    oldServer: tabs(onJoinedServer(threeInMain, "old"), threeAndThread),
    onlyThread: badge(nothing, { main: [], threads: [thread("working", "running")] }),
  },
  threadFinished: {
    host: tabs(twoLeft, sideFinished),
    newServer: tabs(onJoinedServer(twoLeft, "new"), sideFinished),
    oldServer: tabs(onJoinedServer(twoLeft, "old"), sideFinished),
    popover: listed(twoLeft, sideFinished),
  },
  manyRunning: listed(nothing, {
    main: Array.from({ length: 30 }, (_, index) => card(`many-${index}`)),
  }),
  threadsToRead: threadsToRead(
    [thread("idle", "idle"), thread("closed", "closed"), thread("works", "running")],
    () => false,
  ).map(({ id }) => id),
  capability: {
    v10: teamCapabilitiesForProtocol(TEAM_PROTOCOL_V10).includes(AGENT_SUBAGENT_TURNS_CAPABILITY),
    v9: teamCapabilitiesForProtocol(TEAM_PROTOCOL_V9).includes(AGENT_SUBAGENT_TURNS_CAPABILITY),
  },
};
const expected: typeof actual = {
  threeAndThread: { host: 3, newServer: 3, oldServer: 3, popover: 3 },
  fiveInTwoChats: { host: 5, newServer: 5, oldServerAllLoaded: 5, popover: 5 },
  staleCard: { newServer: 0, oldServer: 0 },
  perThread: {
    host: { main: 2, side: 3, sidebar: 5 },
    newServer: { main: 2, side: 3, sidebar: 5 },
    newServerThreadNotOpen: { main: 2, side: 3, sidebar: 5 },
    oldServer: { main: 2, side: 3, sidebar: 5 },
    popover: 5,
  },
  threadWithoutSubagents: {
    host: { main: 3, working: 0, sidebar: 3 },
    newServer: { main: 3, working: 0, sidebar: 3 },
    oldServer: { main: 3, working: 0, sidebar: 3 },
    onlyThread: 0,
  },
  threadFinished: {
    host: { main: 2, side: 0, sidebar: 2 },
    newServer: { main: 2, side: 0, sidebar: 2 },
    oldServer: { main: 2, side: 0, sidebar: 2 },
    popover: 2,
  },
  manyRunning: 30,
  threadsToRead: ["works", "idle"],
  capability: { v10: true, v9: false },
};
let passed = false;
try {
  assert.deepEqual(actual, expected);
  const bad = {
    type: "runtime-snapshot",
    snapshot: { ...nothing, subagentTurns: [{ botId: AGENT_ID, running: 1 }] },
  };
  assert.equal(
    decodeTeamProtocolV8BaseCurrentEvent(
      JSON.parse(JSON.stringify({ ...bad, snapshot: { ...bad.snapshot, bots: [] } })),
    ).kind,
    "invalid",
  );
  passed = true;
} finally {
  mkdirSync(OUT, { recursive: true });
  const report = `${JSON.stringify({ passed, actual, expected }, null, 2)}\n`;
  writeFileSync(`${OUT}/report.json`, report);
  process.stdout.write(report);
}
