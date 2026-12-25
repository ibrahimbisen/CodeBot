// biome-ignore-all lint: a recording tool for the Rust tests; it feeds the TS service fakes (`as never`, open records).
// biome-ignore-all plugin: same.
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Effect } from "effect";
import { strToU8, unzipSync, zipSync } from "fflate";
import { InstanceTransferService } from "../../../src/main/instance-transfer-service";
import { exportWorkflows, importWorkflows } from "../../../src/main/instance-transfer-workflows";

const out = join(import.meta.dirname, "../tests/fixtures/transfer-parts.json");
const at = { x: 0, y: 0 };
const node = (id: string, kind: string, fields: Record<string, unknown>, extra: Record<string, unknown> = {}) => ({
  id,
  kind,
  at,
  fields,
  ...extra,
});
const edge = (id: string, from: string, to: string, extra: Record<string, unknown> = {}) => ({
  id,
  from,
  to,
  type: "text",
  ...extra,
});
const graph = (nodes: unknown[], edges: unknown[] = []) => ({ nodes, edges, strokes: [] });

const agentKeys = { alpha: "alpha", "Odd Id!": "agent-2" };
const channelKeys = { "chan-one": "chan-one", "Bad Id!": "channel-2" };

const plain = graph(
  [
    node("n1", "trigger", { trigger: "manual" }),
    node("n2", "agent", { agentId: "alpha", instruction: "Check the text." }),
    node("n3", "agent", { agentId: "gone", instruction: "Nobody." }),
    node("n4", "asset", { fileId: "file-1" }),
    node("n5", "output", { output: "channel", channelId: "Bad Id!" }),
  ],
  [edge("e1", "n1", "n2"), edge("e2", "n2", "n5")],
);
const linked = graph(
  [
    node("n1", "trigger", {
      trigger: "message",
      connectionId: "conn-1",
      placeId: "place-1",
      agentId: "Odd Id!",
      channelId: "chan-one",
      roles: "role-1",
    }),
    node("n2", "output", { output: "message", connectionId: "trigger", placeId: "trigger" }),
    node("n3", "output", { output: "message", connectionId: "conn-1", placeId: "trigger" }),
    node("n4", "output", { output: "message", connectionId: "unlinked", placeId: "place-2" }),
  ],
  [edge("e1", "n1", "n2"), edge("e2", "n1", "n3")],
);
const webhook = graph([
  node("n1", "trigger", { trigger: "webhook" }),
  node("n2", "agent", { agentId: "alpha", instruction: "Read it." }),
]);
const followed = graph([node("n1", "output", { output: "message", connectionId: "trigger", placeId: "trigger" })]);

const summary = (title: string) => ({
  id: `workflow-${title}`,
  title,
  steps: 1,
  updatedAt: "2026-01-01T00:00:00.000Z",
  lastRun: null,
});
const stored = [
  { summary: summary("Plain"), graph: plain },
  { summary: summary("Linked"), graph: linked },
  { summary: summary("Newer"), graph: plain, needsNewerApp: true },
  { summary: summary("Hook"), graph: webhook },
  { summary: summary("Follows"), graph: followed },
];
const map = (values: Record<string, string>) => new Map(Object.entries(values));
const exportWarnings: string[] = [];
const exported = exportWorkflows(
  stored.map(({ summary, graph, needsNewerApp }) => ({
    title: summary.title,
    graph,
    ...(needsNewerApp ? { needsNewerApp } : {}),
  })) as never,
  map(agentKeys),
  map(channelKeys),
  exportWarnings,
);

const values = [
  ...exported,
  "not a workflow",
  { title: " ", graph: plain },
  { title: "x".repeat(161), graph: plain },
  { title: "No graph" },
  { title: "Two same ids", graph: graph([node("n1", "text", { text: "a" }), node("n1", "text", { text: "b" })]) },
  { title: "Fails", graph: plain },
  {
    title: "Unknown step",
    graph: graph(
      [
        node("n1", "teleport", { stepName: "Beam", other: 1 }),
        node("n2", "teleport", { text: "Kept text" }),
        node("n3", "teleport", {}),
        node("n4", "text", { text: "Known" }),
      ],
      [edge("e1", "n1", "n4"), edge("e2", "n4", "n3")],
    ),
  },
  { title: "Unknown value", graph: graph([node("n1", "trigger", { trigger: "moonrise" })]) },
  { title: "Newer format", graph: plain, format: 99 },
];
const agentIds = { alpha: "new-alpha", "agent-2": "new-odd" };
const channelIds = { "channel-2": "new-channel" };
const created: unknown[] = [];
const importWarnings: string[] = [];
await Effect.runPromise(
  importWorkflows(
    values,
    {
      workflows: () => Effect.succeed([]),
      createWorkflow: (input) => {
        if (input.title === "Fails") return Effect.fail(new Error("The store is full."));
        created.push(input);
        return Effect.succeed(null);
      },
    },
    map(agentIds),
    map(channelIds),
    importWarnings,
  ),
);

const folder = join(tmpdir(), `transfer-parts-${process.pid}`);
mkdirSync(join(folder, "alpha"), { recursive: true });
const agent = {
  id: "alpha",
  name: "Alpha",
  title: "",
  description: "",
  avatarSeed: "seed",
  avatarHue: null,
  provider: "claude",
  model: "claude-sonnet",
  reasoningEffort: "high",
  notifications: true,
  workspacePath: join(folder, "alpha"),
};
const members = [
  {
    accountId: "user-1",
    server: "needs-me",
    agents: [
      { agentId: "alpha", level: "nothing" },
      { agentId: "gone", level: "all" },
    ],
    pins: [
      { kind: "agent", id: "alpha" },
      { kind: "channel", id: "gone" },
    ],
  },
  { accountId: "user-2", server: null, agents: [], pins: [] },
];
const service = (memberPreferences: unknown, log: unknown[] = []) =>
  new InstanceTransferService({
    agents: {
      listAgents: () => (memberPreferences ? [agent] : []),
      resolveAvatar: () => null,
      listRoutines: () => [],
      getMemorySelection: () => ({ selections: [] }),
      listMemories: () => [],
      memoryLimit: () => 200,
      initializeMemorySelection: () => Effect.void,
      listModels: () => [{ provider: agent.provider, id: agent.model }],
      createAgentProfile: () => Effect.succeed({ ...agent, id: "new-alpha" }),
      updateAgent: () => Effect.succeed({ ...agent, id: "new-alpha" }),
      deleteAgent: () => Effect.void,
      channels: { store: { ids: () => [] } },
    },
    skills: { library: () => ({ list: () => Effect.succeed([]) }) },
    settings: { signedInProviders: () => [], providersOff: () => [] },
    sharedRoot: join(folder, "shared"),
    channelActor: () => ({ id: "owner-1", name: "Olive" }),
    ownerMemberId: () => "owner-1",
    memberPreferences: memberPreferences ?? {
      read: () => [],
      apply: (preferences: { accountId: string }, owner: boolean) => {
        log.push({ preferences, owner });
        return preferences.accountId === "user-fails" ? Effect.fail(new Error("no")) : Effect.succeed(true);
      },
    },
    appVersion: "1.2.3",
    timezone: () => "UTC",
  } as never);
const zip = join(folder, "members.zip");
await Effect.runPromise(
  service({ read: () => members, apply: () => Effect.succeed(true) }).exportTo(zip, {
    agentIds: ["alpha"],
    includeFiles: false,
    includeSettings: false,
    includeHistory: false,
    includeServerPreferences: true,
  } as never),
);
const archive = unzipSync(readFileSync(zip));
const manifestName = Object.keys(archive)[0] as string;
const manifest = JSON.parse(new TextDecoder().decode(archive[manifestName]));
const memberValues = [
  ...manifest.memberPreferences,
  "not a member",
  { accountId: 4, server: null, agents: [], pins: [] },
  { accountId: "y".repeat(129), server: null, agents: [], pins: [] },
  {
    accountId: "user-3",
    server: "sometimes",
    agents: [{ agentId: "alpha", level: "sometimes" }, { agentId: "Bad Key!", level: "all" }, "x"],
    pins: [
      { kind: "task", id: "alpha" },
      { kind: "agent", id: "unknown" },
      { kind: "agent", id: "alpha" },
    ],
  },
  { accountId: "user-fails", server: "all", agents: [], pins: [] },
  { accountId: "user-fails" },
];
writeFileSync(
  zip,
  zipSync({
    ...archive,
    [manifestName]: strToU8(JSON.stringify({ ...manifest, memberPreferences: memberValues })),
  }),
);
const applied: unknown[] = [];
const target = service(undefined, applied);
const preview = await Effect.runPromise(target.stage(zip));
const result = await Effect.runPromise(
  target.apply({ token: preview.token, keys: ["alpha"], includeSettings: false, includeServerPreferences: true } as never),
);
rmSync(folder, { recursive: true, force: true });

writeFileSync(
  out,
  `${JSON.stringify(
    {
      workflows: {
        stored,
        agentKeys,
        channelKeys,
        exported,
        exportWarnings,
        values,
        agentIds,
        channelIds,
        created,
        importWarnings,
      },
      members: {
        stored: members,
        exported: manifest.memberPreferences,
        values: memberValues,
        applied,
        warnings: result.warnings,
      },
    },
    null,
    2,
  )}\n`,
);
console.log(`recorded ${exported.length} workflows out, ${created.length} in, ${applied.length} members`);
