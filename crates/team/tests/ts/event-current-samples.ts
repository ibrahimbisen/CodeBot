// Valid current-shape event samples of the base adapters (shared by record-events-current.ts and record-events-decode.ts).
import { FEATURE_SAMPLES } from "./adapter-samples-features";
import { T, type Sample } from "./adapter-samples";
import { S } from "./event-samples";

export const X: Sample[] = [...S];
const ev = (value: any) => X.push({ id: `event ${value.type} #${X.length}`, method: "EVENT", path: "/event", kind: "res", status: 200, value });
const features = (path: RegExp) => FEATURE_SAMPLES.filter((s) => s.kind === "res" && s.status === 200 && s.method === "GET" && path.test(s.path)).map((s) => s.value as any);
for (const value of features(/\/conversation$/)) ev({ type: "conversation", snapshot: value });
for (const value of features(/\/conversation-page$/)) ev({ type: "conversation-page", page: value });
for (const value of features(/^\/v1\/agents\/usage$/).slice(0, 3)) ev({ type: "usage-changed", usage: value });
for (const value of features(/^\/v1\/agents$/)) ev({ type: "agents-changed", agents: value });
for (const value of features(/\/queue$/)) ev({ type: "queue-changed", snapshot: value });
const question = { id: "a", header: "H", question: "Q?", isSecret: false, multiSelect: true, options: [{ label: "L", description: "D" }] };
ev({ type: "prompt", requestId: "q1", agentId: "agent-1", threadId: "th1", turnId: "t1", questions: [question, { ...question, id: "b", multiSelect: false }] });
const secret = { method: "otp", origin: "https://example.com", digits: 6, requiresReload: true };
const takeover = { requestId: "r1", agentId: "agent-1", threadId: "th1", turnId: "t1", tabId: "tab1" };
ev({ type: "browser-takeover-requested", request: { ...takeover, secret, reason: "sign-in-blocked", vaultSkip: "no-secret" } });
const state = { agentId: "agent-1", threadId: "th1", usage: { usedTokens: 10, windowTokens: 100, autoCompactAt: 0.5, nativeManaged: false, estimated: true, categories: [{ category: "tools", tokens: 3 }, { category: "future", tokens: 1, extra: 2 }] }, compaction: { id: "c1", startedAt: 5, status: "running", beforeTokens: 9, reason: "cacheExpiry" }, extra: 1 };
ev({
  type: "runtime-snapshot",
  snapshot: {
    agents: [{ id: "agent-1", name: "Bot", notifications: true, preview: "hi", updatedAt: T, avatarSeed: "seed:1", avatarHue: 30, avatarUrl: null }],
    activeTurns: [], work: [], latestMessages: [], attentionComplete: true,
    pendingPrompts: [{ requestId: "q1", agentId: "agent-1", threadId: "th1", turnId: "t1", questions: [question] }],
    pendingApprovals: [],
    pendingBrowserTakeovers: [{ ...takeover, secret, reason: "sign-in-blocked", vaultSkip: "agent-script" }],
    failedTurns: [],
    contextStates: [state, { ...state, threadId: "th2", compaction: null, usage: null }],
    threadContextStates: [state],
    backgroundWork: [{ agentId: "agent-1", taskId: null, since: 5, extra: true }, { agentId: "agent-2", taskId: "t1", since: 6 }],
    subagentTurns: [{ agentId: "agent-1", turnId: "t1", running: 2, since: 4, threads: [{ threadId: "th1", running: 2, extra: true }], extra: true }, { agentId: "agent-2", turnId: "t2" }],
  },
});
ev({ type: "error", agentId: "agent-1", code: "boom", message: "failed", link: "https://example.com/help" });
ev({ type: "error", agentId: "agent-1", code: "boom", message: "failed", link: "http://example.com/help" });
ev({ type: "turn-progress", agentId: "agent-1", threadId: "th1", turnId: "t1", detail: "working", running: true, activity: "reading" });
ev({ type: "turn-completed", agentId: "agent-1", threadId: "th1", turnId: "t1", status: "completed", origin: "routine", quiet: true });

