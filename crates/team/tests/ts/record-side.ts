// Records side-routes.ts (channels, MCP, storage, attachment preview, optional capability helpers) into
// crates/team/tests/fixtures/adapter-side.json. Run: NOPAD=1 MAX=14 bun crates/team/tests/ts/record-side.ts
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { teamSideRouteCodec, type TeamSideRouteOptions } from "../../../../packages/contracts/src/team-protocol/side-routes";
import { record, save, type FnTable } from "./adapter-lib";
import type { Sample } from "./adapter-samples";

const T = "2026-08-30T10:00:00.000Z";
const J = JSON.stringify;
const S: Sample[] = [];
const req = (path: string, value: unknown) => S.push({ id: `req ${path} #${S.length}`, method: "POST", path, kind: "req", status: 200, value });
const res = (path: string, value: unknown, status = 200) => S.push({ id: `res ${path} ${status} #${S.length}`, method: "POST", path, kind: "res", status, value });

// ---- channels
const draft = { name: "Team", title: "Lead", instructions: "Do it", members: [{ agentId: "a1" }, { agentId: "a2" }], leadAgentId: "a1" };
const draftExtra = { ...draft, isolated: true, icon: { name: "star", hue: 10 }, browser: { kind: "member", agentId: "a1" } };
const channel = { ...draftExtra, id: "c1", archived: false, revision: 3, createdAt: T, imageUrl: "codebot-avatar://channel/x" };
const summary = { ...channel, unreadCount: 1, activeTasks: 2, lastMessage: { authorName: "Ann", text: "hi", at: T, author: { kind: "agent", id: "a1" }, status: "completed" }, threads: [{ agentId: "a1", threadId: "th1" }], openTasks: 2 };
const task = (id: string, state: string, extra: object = {}) => ({
  id, channelId: "c1", parentTaskId: null, rootTaskId: id, ownerAgentId: "a1", requestMessageId: "m1", instruction: "go", attachmentDraftIds: ["d1"],
  expectedResult: "done", sourceMessageIds: ["m1"], dependencies: ["t0"], resources: ["r"], state, revision: 1, assignmentCount: 0, error: null, ...extra,
});
const message = { id: "msg1", turnId: "t1", author: "assistant", text: "Hello", createdAt: T, status: "completed", itemType: "message", source: "agent" };
const entry = { id: "m1", channelId: "c1", sequence: 1, author: { kind: "agent", id: "a1", name: "Bot" }, taskId: "t1", superseded: false, message };
const page = {
  channel, messages: [entry, { ...entry, id: "m2", taskId: null, message: { ...message, id: "msg2", uiBlocks: [{ id: "b1", kind: "note", text: "x" }] } }],
  tasks: [task("t1", "waiting", { seenDependencies: ["t0"] }), task("t2", "queued")], olderCursor: null, throughSequence: 1,
  waits: [{ taskId: "t2", agentId: "a1", reason: "agent-busy", channelId: "c2", channelName: "Other" }], olderCount: 5, oldestAt: T,
};
const schedules = [{ kind: "daily", time: "09:30" }, { kind: "hourly", minute: 5 }, { kind: "custom", expression: "*/5 * * * *" }];
const routine = (schedule: unknown) => ({ id: "r1", channelId: "c1", name: "Daily", instruction: "do", active: true, timezone: "UTC", trigger: { id: "tr1", routineId: "r1", schedule, nextRunAt: T, createdAt: T, updatedAt: T }, createdAt: T, updatedAt: T });
const run = { id: "run1", channelId: "c1", routineId: "r1", triggerId: null, kind: "manual", scheduledFor: T, routineName: "Daily", instruction: "i", requestMessageId: null, status: "queued", error: null, createdAt: T, updatedAt: T };
const memory = { id: "mem1", channelId: "c1", text: "remember", origin: "manual", sourceTurnId: null, createdAt: T, updatedAt: T };

req("/v1/channels", {});
req("/v1/channels/delete", { channelId: "c1" });
req("/v1/channels/read", { channelId: "c1", beforeSequence: 4 });
req("/v1/channels/commands", { type: "save", operationId: "o1", channelId: "c1", draft: draftExtra, update: true });
req("/v1/channels/commands", { type: "save", operationId: "o1", channelId: "c1", draft: { name: "N", purpose: "why", members: [], leadAgentId: null } });
req("/v1/channels/commands", { type: "archive", operationId: "o1", channelId: "c1" });
req("/v1/channels/commands", { type: "read", operationId: "o1", channelId: "c1", throughSequence: 3 });
req("/v1/channels/commands", { type: "send", operationId: "o1", channelId: "c1", text: "hi", recipientAgentId: null, replyToMessageId: "m0", attachmentDraftIds: ["d1", "d2"] });
req("/v1/channels/commands", { type: "stop", operationId: "o1", channelId: "c1", taskId: "t1", recipientAgentId: "a1" });
req("/v1/channels/memories", { channelId: "c1" });
req("/v1/channels/memories/create", { channelId: "c1", text: "m" });
req("/v1/channels/memories/update", { channelId: "c1", memoryId: "mem1", text: "m" });
req("/v1/channels/memories/delete", { channelId: "c1", memoryId: "mem1" });
req("/v1/channels/memories/clear", { channelId: "c1" });
req("/v1/channels/routines", { channelId: "c1" });
for (const schedule of schedules) req("/v1/channels/routines/create", { channelId: "c1", name: "N", instruction: "i", active: true, timezone: "UTC", schedule });
req("/v1/channels/routines/update", { channelId: "c1", routineId: "r1", name: "N", instruction: "i", active: false, schedule: schedules[0] });
req("/v1/channels/routines/delete", { channelId: "c1", routineId: "r1" });
req("/v1/channels/routines/test", { channelId: "c1", routineId: "r1" });
req("/v1/channels/routines/runs", { channelId: "c1", routineId: "r1", limit: 20 });
req("/v1/channels/image", {});
res("/v1/channels", [summary, { ...summary, lastMessage: null, threads: [] }]);
res("/v1/channels/read", page);
res("/v1/channels/commands", channel);
res("/v1/channels/image", channel);
res("/v1/channels/delete", null);
res("/v1/channels/memories", [memory]);
res("/v1/channels/memories/create", memory);
res("/v1/channels/memories/clear", null);
res("/v1/channels/routines", [routine(schedules[0]), routine(schedules[2])]);
res("/v1/channels/routines/create", routine(schedules[1]));
res("/v1/channels/routines/test", run);
res("/v1/channels/routines/runs", [run]);
res("/v1/channels/commands", { error: "boom" }, 500);
// ---- MCP
const config = { id: "mcp1", name: "Srv", transport: "stdio", enabled: true, command: "node", args: ["a"], env: [{ key: "K", value: "V" }], envPassthrough: ["PATH"], workingDirectory: "/w", url: "", headers: [{ key: "H", value: "V" }] };
req("/v1/mcp-servers", {});
req("/v1/mcp-servers/save", { config });
req("/v1/mcp-servers/delete", { mcpServerId: "mcp1" });
req("/v1/mcp-servers/toggle", { mcpServerId: "mcp1", enabled: false });
req("/v1/mcp-servers/test", { config: { ...config, id: "" } });
res("/v1/mcp-servers", [config]);
res("/v1/mcp-servers/save", Array.from({ length: 40 }, (_, i) => ({ ...config, id: `m${i}` })));
res("/v1/mcp-servers/test", { toolCount: 3, error: null });
res("/v1/mcp-servers/test", { error: "x" }, 400);
// ---- storage
const file = { id: "f1", name: "a.png", size: 12, kind: "image", mimeType: "image/png", previewKind: "image", previewUrl: null, source: "attachment", agentId: "a1", conversation: { id: "cv1", title: "T" }, messageId: "m1", createdAt: T, status: "available", deletable: true };
const usage = {
  scope: "host", agentId: null, conversationId: null, scannedAt: T, freeBytes: 100, breakdown: [{ category: "chats", bytes: 5, removable: false }],
  agents: [{ agentId: "a1", bytes: 1, fileCount: 2, conversationCount: 3 }], conversations: [{ id: "cv1", title: "T", agentId: "a1", bytes: 1, fileCount: 1, messageCount: 4 }],
  files: [{ ...file, workflow: { id: "w1", name: "Flow", folder: { id: "fo1", name: "F" } } }, { ...file, id: "f2", workflow: { id: "w2", name: "Other", folder: null } }, { ...file, id: "f3" }], truncated: false,
};
req("/v1/storage/usage", { scope: "agent", agentId: "a1", conversationId: "cv1", force: true });
req("/v1/storage/delete-file", { fileId: "f1" });
req("/v1/storage/clear", { category: "logs" });
res("/v1/storage/usage", usage);
res("/v1/storage/clear", {});
req("/v1/attachments/att1/preview", {});
res("/v1/attachments/att1/preview", null);
res("/v1/attachments/att1/preview", { error: "gone", code: "x" }, 404);
// ---- admin routes with capability variants
const acct = (id: string) => ({ id, label: null, email: "a@b.c", state: "ok", message: null });
const ids = Array.from({ length: 15 }, (_, i) => `a${(i + 1).toString(16).padStart(16, "0")}`);
res("/v1/admin/providers/accounts/list", { providers: [{ provider: "codex", accounts: [acct("default"), ...ids.map(acct)] }], agents: [{ agentId: "a1", accountId: "default" }] });
res("/v1/admin/providers/accounts/list", { providers: [{ provider: "codex", accounts: [acct("default")] }], agents: [] });
const usageWindow = { usedPercent: 12.5, windowDurationMins: 10_080, resetsAt: 1_797_292_800 };
const usageDetails = {
  tertiary: usageWindow,
  groups: [{ name: "Fable", models: [], primary: null, secondary: usageWindow }],
  readFailed: true,
  signInRequired: true,
  readAt: 1_797_000_000,
  accountKey: "0123456789abcdef",
};
const usageReading = { id: "claude", primary: null, secondary: usageWindow, ...usageDetails };
res("/v1/admin/providers/accounts/usage", { limits: [{ ...usageReading, accountId: "default" }], signIns: [usageReading] });
const model = { id: "m", name: "M", description: "d", defaultReasoningEffort: "low", supportedReasoningEfforts: ["low"], reasoningEffortConfigurable: true };
res("/v1/admin/providers/accounts/models", { providers: [{ provider: "codex", accounts: [{ accountId: "default", models: [model] }, ...ids.map((accountId) => ({ accountId, models: [] }))] }] });
res("/v1/admin/providers/accounts/pool", { pools: [{ provider: "codex", leftOut: ["default", ...ids.slice(0, 12)], inUse: null }] });
res("/v1/admin/providers/accounts/pool", { pools: [{ provider: "codex", leftOut: ["default"], inUse: "default" }] });
res("/v1/admin/providers/usage-reset/list", { accounts: [{ provider: "codex", accountId: "default", available: 2 }, ...ids.map((accountId) => ({ provider: "codex", accountId, available: 1 }))] });
req("/v1/admin/providers/accounts/pool/update", { provider: "codex", enabled: true, leftOut: ["default", ...ids.slice(0, 12)] });
req("/v1/admin/providers/accounts/pool/update", { provider: "codex", enabled: false, leftOut: [] });
res("/v1/admin/mcp-servers/sign-ins", Array.from({ length: 50 }, (_, i) => ({ mcpServerId: `m${i}`, signedIn: i % 2 === 0 })));
res("/v1/admin/mcp-servers/sign-out", [{ mcpServerId: "m1", signedIn: false }]);
const connection = (platform: string) => ({ connectionId: "cn1", platform, connectionName: "Conn", places: [{ id: "p1", name: "P" }], placesFailed: false });
res("/v1/admin/routine-results/options", { connections: [connection("slack"), connection("whatsapp")] });
res("/v1/admin/routine-results/options", { connections: [connection("telegram")] });
const destination = (platform: string) => ({ destination: { connectionId: "cn1", platform, connectionName: "Conn", placeId: "p1", placeName: "P" } });
res("/v1/admin/routine-results/destination", destination("whatsapp"));
res("/v1/admin/routine-results/destination", destination("discord"));
res("/v1/admin/routine-results/destination/update", destination("whatsapp"));
res("/v1/channels/context/clear", {});
req("/v1/channels/context/clear", { channelId: "c1" });
const tasksFixture = JSON.parse(readFileSync(join(import.meta.dir, "..", "fixtures", "wire-conversation.json"), "utf8"))["/v1/agent-tasks/read"];
const accepted = tasksFixture.response.find((c: any) => (c.status ?? 200) < 400 && c.result.text);
if (accepted) res("/v1/agent-tasks/read", accepted.input);

const FLAGS = ["historyExtent", "channelAttention", "agentTaskUiBlocks", "channelIsolation", "channelPicture", "channelBrowser", "channelSeenSubtasks", "channelTaskWaits", "mcpManyServers", "providerManyAccounts", "providerAccountUsageDetails", "routineResultsWhatsApp", "storageWorkflowFiles"] as const;
const ALL = Object.fromEntries(FLAGS.map((f) => [f, true])) as TeamSideRouteOptions;
const codec = (path: string) => {
  const found = teamSideRouteCodec(path);
  if (!found) throw new Error(`no side codec for ${path}`);
  return found;
};
const table: FnTable = {
  toWire: (_sample, value) => J(value),
  c: { req: {}, res: {} },
  w: { req: {}, res: {} },
};
table.c.req["s.n.req"] = (s, v) => J(codec(s.path).request(s.path, v, {}));
table.c.req["s.u.req"] = (s, v) => J(codec(s.path).request(s.path, v));
table.c.req["s.a.req"] = (s, v) => J(codec(s.path).request(s.path, v, ALL));
for (const flag of ["channelIsolation", "channelPicture", "channelBrowser", "providerManyAccounts"] as const)
  table.c.req[`s.${flag}.req`] = (s, v) => J(codec(s.path).request(s.path, v, { [flag]: true }));
table.c.res["s.n.res"] = (s, v) => J(codec(s.path).response(s.path, s.status, v, {}));
table.c.res["s.u.res"] = (s, v) => J(codec(s.path).response(s.path, s.status, v));
table.c.res["s.a.res"] = (s, v) => J(codec(s.path).response(s.path, s.status, v, ALL));
for (const flag of FLAGS) table.c.res[`s.${flag}.res`] = (s, v) => J(codec(s.path).response(s.path, s.status, v, { [flag]: true }));
const out = record(table, Number(process.env.MAX ?? 14), S);
save(join(import.meta.dir, "..", "fixtures", "adapter-side.json"), { samples: out.samples, cases: out.cases });
console.log("side samples", out.samples.length, "cases", out.cases.length);
for (const failed of out.failedBases.slice(0, 400)) console.log("BASE FAILS", failed);
