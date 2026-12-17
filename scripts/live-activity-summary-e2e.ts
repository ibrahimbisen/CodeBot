import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { EventEmitter } from "node:events";
import type { AgentEvent, AgentRuntimeSnapshot } from "@codebot/contracts/ipc";
import type { LiveActivityRelayPush } from "@codebot/contracts/live-activity-relay";
import { isDynamicRecord } from "@codebot/contracts/runtime-values";
import {
  encodeLiveActivityBytes,
  LIVE_ACTIVITY_SECRET_BYTES,
  liveActivityKeys,
} from "@codebot/team-client/live-activity-seal";
import { Effect } from "effect";
import { LiveActivityPushService } from "../src/main/live-activity-push";
import { openSealedLiveActivity } from "./phone-live-activity-open";

// The summary Live Activity (modes "Everything working" and "One server"): the host sends the working agents, the
// running subagents and the server name, and ends with an "All idle" state.
const readOptions = {
  excludeRoutineEvents: true,
  excludeRoutineRunEvents: true,
  excludeHostedSiteEvents: true,
  excludeRoutineQuietAnswers: true,
};
const events = new EventEmitter<{ event: [AgentEvent] }>();
const working = new Set<string>();
const subagents = new Map<string, number>();
const pushes: LiveActivityRelayPush[] = [];

const agentIds = ["agent-a", "agent-b"];
function snapshot(): AgentRuntimeSnapshot {
  return {
    agents: agentIds.map((id) => ({
      id,
      name: id === "agent-a" ? "Agent A" : "Agent B",
      notifications: true,
      preview: "",
      updatedAt: "2026-10-30T00:00:00.000Z",
      avatarSeed: id,
      avatarHue: null,
      avatarUrl: null,
    })),
    activeTurns: [...working].map((agentId) => ({ agentId, threadId: agentId, turnId: `${agentId}-turn` })),
    work: [],
    latestMessages: [],
    attentionComplete: true,
    pendingPrompts: [],
    pendingApprovals: [],
    pendingBrowserTakeovers: [],
    failedTurns: [],
    subagentTurns: [...subagents].map(([agentId, running]) => ({ agentId, turnId: `${agentId}-sub`, running })),
  };
}

const service = new LiveActivityPushService({
  agents: {
    on: (_name: "event", listener: (event: AgentEvent) => void) => events.on("event", listener),
    off: (_name: "event", listener: (event: AgentEvent) => void) => events.off("event", listener),
    listAgents: () => [],
    getRuntimeSnapshot: snapshot,
    listConversationReads: () => ({}),
  },
  send: (push) =>
    Effect.sync(() => {
      pushes.push(push);
      return "sent" as const;
    }),
  memberActive: () => true,
  randomBytes: (size) => new Uint8Array(randomBytes(size)),
});

const secret = randomBytes(LIVE_ACTIVITY_SECRET_BYTES);
const keys = liveActivityKeys(new Uint8Array(secret));
service.register(
  "iphone",
  { memberId: "member", hiddenAgentIds: () => new Set(), readOptions },
  {
    serverId: "server-1",
    token: "ab".repeat(32),
    environment: "development",
    secret: encodeLiveActivityBytes(new Uint8Array(secret)),
    locale: "en",
    away: true,
    photos: [],
    summary: true,
    serverName: "Studio",
  },
);

async function lastProps(from: number) {
  const deadline = Date.now() + 20_000;
  while (Date.now() < deadline) {
    const push = pushes.at(-1);
    if (pushes.length > from && push?.sealed) {
      const text = openSealedLiveActivity(
        push.sealed,
        encodeLiveActivityBytes(keys.seal),
        encodeLiveActivityBytes(keys.tag),
      );
      assert.ok(text, "The sealed push does not open.");
      const props = JSON.parse(text);
      assert.ok(isDynamicRecord(props), "The sealed push is not an object.");
      return props;
    }
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  throw new Error("No push in 20 seconds.");
}

const first = await lastProps(0);
assert.equal(first.title, "All idle");
assert.equal(first.label, "Studio");

working.add("agent-a");
subagents.set("agent-a", 2);
const event: AgentEvent = { type: "runtime-snapshot", snapshot: snapshot() };
events.emit("event", event);
let seen = await lastProps(pushes.length);
for (let attempt = 0; attempt < 5 && seen.title === "All idle"; attempt += 1) seen = await lastProps(pushes.length);
assert.equal(seen.title, "1 agent working");
assert.equal(seen.detail, "Agent A · Studio · 2 subagents");
assert.equal(seen.compact, "1");

await Effect.runPromise(service.dispose());
process.stdout.write("live-activity-summary-e2e passed\n");
process.exit(0);
